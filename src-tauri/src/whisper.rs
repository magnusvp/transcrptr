//! Whisper-motorn (whisper.cpp via whisper-rs). Vulkan på Windows, Metal på macOS.

use crate::engine::Engine;
use crate::log_line;
use crate::types::{TokenInfo, TranscriptSegment};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

/// Rensar whisper-specialtokens som <|nospeech|> samt ersättningstecken.
pub(crate) fn clean_whisper_text(s: &str) -> String {
    let mut result = s.to_string();
    while let Some(start) = result.find("<|") {
        if let Some(rel_end) = result[start..].find("|>") {
            result.replace_range(start..start + rel_end + 2, "");
        } else {
            break;
        }
    }
    result.retain(|c| c != '\u{FFFD}');
    result.trim().to_string()
}

// Cap n_threads till ett säkert värde. Default = 4 (whisper.cpp:s original-default).
// På Intel-laptops med 20+ logiska kärnor kan whisper.cpp krascha; vi cap:ar vid 16.
fn thread_count(user_pref: Option<u32>) -> i32 {
    let detected = num_cpus::get() as u32;
    let chosen = user_pref.unwrap_or(4).clamp(1, detected.min(16));
    log_line(&format!(
        "thread_count: requested={user_pref:?}, detected_cpus={detected}, chosen={chosen}"
    ));
    chosen as i32
}

/// En GPU så som whisper.cpp numrerar dem: `index` är det värde som `gpu_device` ska ha.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GpuDevice {
    pub(crate) index: i32,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) integrated: bool,
    pub(crate) memory_total_mb: u64,
}

/// Räknar upp grafikkorten via ggml:s backend-register, i exakt samma ordning som
/// whisper.cpp använder för `gpu_device` (bara GPU- och IGPU-enheter räknas).
/// Utan Vulkan i bygget blir listan tom.
pub(crate) fn list_gpu_devices() -> Vec<GpuDevice> {
    use std::ffi::CStr;
    use whisper_rs_sys as sys;
    let mut out = Vec::new();
    unsafe {
        let mut index = 0i32;
        for i in 0..sys::ggml_backend_dev_count() {
            let dev = sys::ggml_backend_dev_get(i);
            let t = sys::ggml_backend_dev_type(dev);
            let integrated = t == sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU;
            if t != sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU && !integrated {
                continue;
            }
            let mut props: sys::ggml_backend_dev_props = std::mem::zeroed();
            sys::ggml_backend_dev_get_props(dev, &mut props);
            let text = |p: *const std::os::raw::c_char| {
                if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
            };
            out.push(GpuDevice {
                index,
                name: text(props.name),
                description: text(props.description),
                integrated,
                memory_total_mb: (props.memory_total / 1_048_576) as u64,
            });
            index += 1;
        }
    }
    out
}

/// Automatiskt val: första separata grafikkortet, annars första integrerade.
/// whisper.cpp tar annars index 0, som på hybriddatorer ofta är det integrerade kortet.
pub(crate) fn pick_auto_device(devices: &[GpuDevice]) -> Option<i32> {
    devices.iter().find(|d| !d.integrated)
        .or_else(|| devices.first())
        .map(|d| d.index)
}

/// Minsta dedikerade grafikminne för att föreslå KB-whisper Large (q5_0 ca 1 GB vikter
/// plus arbetsminne ca 0,5 GB). Med marginal, eftersom andra program också använder kortet.
pub(crate) const LARGE_MIN_VRAM_MB: u64 = 4000;

/// Föreslagen modell för datorn: Large med ett separat grafikkort med tillräckligt minne,
/// annars Pianissimo (snabbast på processorn). Medium föreslås inte: utan separat kort
/// är den långsam, och med ett räcker det oftast till Large.
pub(crate) fn recommend_model(devices: &[GpuDevice], use_gpu: bool) -> &'static str {
    let strong_gpu = use_gpu
        && devices.iter().any(|d| !d.integrated && d.memory_total_mb >= LARGE_MIN_VRAM_MB);
    if strong_gpu { "large" } else { "pianissimo" }
}

fn load_context(model_path: &Path, use_gpu: bool, gpu_device: Option<i32>) -> Result<WhisperContext, String> {
    let device = match gpu_device {
        Some(d) => d,
        None if use_gpu => {
            let devices = list_gpu_devices();
            for d in &devices {
                log_line(&format!(
                    "GPU {}: {} ({}) {} MB{}",
                    d.index, d.description, d.name, d.memory_total_mb,
                    if d.integrated { ", integrerad" } else { "" }
                ));
            }
            let chosen = pick_auto_device(&devices).unwrap_or(0);
            log_line(&format!("GPU auto: valde index {chosen}"));
            chosen
        }
        None => 0,
    };
    log_line(&format!(
        "WhisperContext init: use_gpu={use_gpu}, gpu_device={device}, model={}",
        model_path.display()
    ));
    let mut params = WhisperContextParameters::default();
    params.use_gpu = use_gpu;
    params.gpu_device = device;
    match WhisperContext::new_with_params(model_path, params) {
        Ok(ctx) => {
            log_line(&format!("WhisperContext OK (gpu={use_gpu}, device={device})"));
            Ok(ctx)
        }
        Err(e) if use_gpu => {
            log_line(&format!("GPU-init misslyckades ({e}) — faller tillbaka till CPU"));
            let mut cpu = WhisperContextParameters::default();
            cpu.use_gpu = false;
            WhisperContext::new_with_params(model_path, cpu)
                .map_err(|e| format!("Kunde inte ladda modell (CPU-fallback): {e}"))
        }
        Err(e) => Err(format!("Kunde inte ladda modell: {e}")),
    }
}

/// Abort-callback för whisper.cpp. `user_data` pekar på en `AtomicBool` som lever under hela anropet.
unsafe extern "C" fn abort_trampoline(user_data: *mut std::ffi::c_void) -> bool {
    if user_data.is_null() {
        return false;
    }
    (*(user_data as *const AtomicBool)).load(Ordering::Relaxed)
}

pub(crate) struct WhisperEngine {
    ctx: WhisperContext,
    language: String,
    initial_prompt: Option<String>,
    n_threads: i32,
}

impl WhisperEngine {
    pub(crate) fn load(
        model_path: &Path,
        use_gpu: bool,
        gpu_device: Option<i32>,
        language: String,
        initial_prompt: Option<String>,
        thread_pref: Option<u32>,
    ) -> Result<Self, String> {
        // Modellen laddas EN gång och återanvänds över alla chunks.
        Ok(Self {
            ctx: load_context(model_path, use_gpu, gpu_device)?,
            language,
            initial_prompt,
            n_threads: thread_count(thread_pref),
        })
    }

    fn prompt(&self, prev_text: Option<&str>) -> String {
        let hint = match self.language.as_str() {
            "sv" => "Följande är en transkribering på svenska.",
            "en" => "The following is a transcription in English.",
            _ => "",
        };
        let mut composed = hint.to_string();
        for part in [prev_text, self.initial_prompt.as_deref()].into_iter().flatten() {
            let part = part.trim();
            if part.is_empty() { continue; }
            if !composed.is_empty() { composed.push(' '); }
            composed.push_str(part);
        }
        composed
    }
}

impl Engine for WhisperEngine {
    fn transcribe_chunk(
        &mut self,
        samples: &[f32],
        offset_ms: i64,
        prev_text: Option<&str>,
        cancel: &AtomicBool,
        on_progress: &(dyn Fn(i32) + Sync),
    ) -> Result<Vec<TranscriptSegment>, String> {
        let composed = self.prompt(prev_text);
        let mut wstate = self.ctx.create_state().map_err(|e| format!("Kunde inte skapa state: {e}"))?;
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_n_threads(self.n_threads);
        match self.language.as_str() {
            "sv" => params.set_language(Some("sv")),
            "en" => params.set_language(Some("en")),
            _ => params.set_language(None),
        }
        if !composed.is_empty() { params.set_initial_prompt(&composed); }
        params.set_print_progress(false);
        params.set_print_special(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_temperature(0.0);
        params.set_no_speech_thold(0.6);
        params.set_suppress_blank(true);
        params.set_split_on_word(true);

        // whisper.cpp anropar callbacken från sin egen tråd; vi skriver bara en atomär
        // och låter en vanlig tråd rapportera, så inget UI-arbete sker inne i C++.
        let progress = Arc::new(AtomicI32::new(0));
        let cb = Arc::clone(&progress);
        params.set_progress_callback_safe(move |p| cb.store(p, Ordering::Relaxed));

        // Avbryt mitt i en del: whisper.cpp frågar abort-callbacken under körningen.
        // Pollningstråden nedan för över `cancel` till flaggan `abort`.
        // OBS: whisper-rs 0.16:s set_abort_callback_safe är trasig (trampolinen tolkar
        // Box<dyn FnMut> som den konkreta closuretypen och läser skräp, vilket avbryter
        // direkt: "failed to encode", GenericError(-6)). Därför en egen C-callback som
        // läser flaggan via en pekare. `abort` lever tills full() har returnerat.
        let abort = Arc::new(AtomicBool::new(false));
        unsafe {
            params.set_abort_callback(Some(abort_trampoline));
            params.set_abort_callback_user_data(Arc::as_ptr(&abort) as *mut std::ffi::c_void);
        }

        let done = AtomicBool::new(false);
        let res = std::thread::scope(|sc| {
            sc.spawn(|| {
                let mut last = -1;
                while !done.load(Ordering::Relaxed) {
                    if cancel.load(Ordering::Relaxed) {
                        abort.store(true, Ordering::Relaxed);
                        break;
                    }
                    let p = progress.load(Ordering::Relaxed);
                    if p != last { on_progress(p); last = p; }
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
            let r = wstate.full(params, samples);
            done.store(true, Ordering::Relaxed);
            r
        });
        log_line("whisper: full() klar");
        if abort.load(Ordering::Relaxed) {
            log_line("whisper: avbruten av användaren");
            drop(wstate);
            return Ok(Vec::new());
        }
        res.map_err(|e| format!("Transkribering misslyckades: {e:?}"))?;

        let mut out = Vec::new();
        for i in 0..wstate.full_n_segments() {
            let seg = wstate.get_segment(i).ok_or("Segment saknas")?;
            let text = seg.to_str_lossy().map_err(|e| format!("Texthämtning: {e:?}"))?;
            let trimmed = clean_whisper_text(text.as_ref());
            if trimmed.is_empty() { continue; }
            // whisper.cpp ger centisekunder → ms
            let t0 = seg.start_timestamp() * 10 + offset_ms;
            let t1 = seg.end_timestamp() * 10 + offset_ms;
            let mut tokens = Vec::new();
            for t in 0..seg.n_tokens() {
                if let Some(tok) = seg.get_token(t) {
                    if let Ok(tt) = tok.to_str_lossy() {
                        let s = tt.into_owned();
                        if s.starts_with("[_") || s.starts_with("<|") { continue; }
                        tokens.push(TokenInfo { text: s, prob: tok.token_probability() });
                    }
                }
            }
            out.push(TranscriptSegment { start_ms: t0, end_ms: t1, text: trimmed, tokens, speaker_id: None });
        }
        log_line(&format!("whisper: {} segment lästa, frigör state", out.len()));
        drop(wstate);
        log_line("whisper: state frigjort");
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(index: i32, integrated: bool) -> GpuDevice {
        GpuDevice { index, name: format!("Vulkan{index}"), description: String::new(), integrated, memory_total_mb: 0 }
    }

    #[test]
    fn auto_valjer_separat_kort_fore_integrerat() {
        assert_eq!(pick_auto_device(&[dev(0, true), dev(1, false)]), Some(1));
    }

    #[test]
    fn auto_tar_integrerat_om_inget_separat_finns() {
        assert_eq!(pick_auto_device(&[dev(0, true)]), Some(0));
    }

    #[test]
    fn auto_utan_gpu_ger_inget() {
        assert_eq!(pick_auto_device(&[]), None);
    }

    fn with_mem(mut d: GpuDevice, mb: u64) -> GpuDevice { d.memory_total_mb = mb; d }

    #[test]
    fn large_foreslas_med_separat_kort_och_tillrackligt_minne() {
        let devs = [with_mem(dev(0, true), 37000), with_mem(dev(1, false), 7948)];
        assert_eq!(recommend_model(&devs, true), "large");
    }

    #[test]
    fn integrerat_kort_raknas_inte_aven_med_mycket_delat_minne() {
        // Intel Arc rapporterar delat systemminne (37 GB på XPS 16), inte eget grafikminne.
        assert_eq!(recommend_model(&[with_mem(dev(0, true), 37000)], true), "pianissimo");
    }

    #[test]
    fn for_lite_grafikminne_eller_gpu_avstangd_ger_pianissimo() {
        assert_eq!(recommend_model(&[with_mem(dev(0, false), 2048)], true), "pianissimo");
        assert_eq!(recommend_model(&[with_mem(dev(0, false), 8192)], false), "pianissimo");
        assert_eq!(recommend_model(&[], true), "pianissimo");
    }

    /// Manuellt test mot riktig modell:
    /// WHISPER_MODEL=<ggml-fil> TEST_WAV=<16 kHz wav> cargo test --release --lib -- --ignored --nocapture whisper_e2e
    #[test]
    #[ignore]
    fn whisper_e2e() {
        let model = std::env::var("WHISPER_MODEL").expect("WHISPER_MODEL");
        let wav = std::env::var("TEST_WAV").expect("TEST_WAV");
        let mut r = hound::WavReader::open(&wav).unwrap();
        let samples: Vec<f32> = r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
        let t0 = std::time::Instant::now();
        let mut e = WhisperEngine::load(Path::new(&model), true, None, "sv".into(), None, Some(4)).unwrap();
        let segs = e.transcribe_chunk(&samples, 0, None, &AtomicBool::new(false), &|p| eprintln!("progress {p}")).unwrap();
        for s in &segs { println!("[{:>7.2} - {:>7.2}] {}", s.start_ms as f64 / 1000.0, s.end_ms as f64 / 1000.0, s.text); }
        println!("{} s ljud på {:.1} s", samples.len() / 16000, t0.elapsed().as_secs_f64());
        assert!(!segs.is_empty());
    }
}
