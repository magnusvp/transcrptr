//! Sessionsmappar, inspelningsfiler, import/återställning och diskinfo.

use std::fs;
use std::path::{Path, PathBuf};
use serde::Serialize;
use sysinfo::Disks;
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;

use crate::audio;
use crate::types::*;
use crate::{log_line, AppState};

/// Returnerar sökvägen till senaste recording.wav (om någon). Används av JS i WASAPI-flödet
/// där pendingRecording.filePath är null — då frågar JS Rust om sökvägen efter stop.
#[tauri::command]
pub(crate) fn get_recording_path(state: tauri::State<'_, AppState>) -> Result<String, String> {
    state.inner().audio_recorder.lock()
        .map_err(|e| format!("Recorder-lås: {e}"))?
        .recording_path.lock()
        .map_err(|e| format!("Path-lås: {e}"))?
        .clone()
        .map(|p| p.to_string_lossy().into_owned())
        .ok_or_else(|| "Ingen aktiv inspelning".to_string())
}

/// Rensar ett användarangivet sessionsnamn så det duger som mappnamn på Windows.
/// Otillåtna tecken blir bindestreck; längden kapas. Tom sträng → None.
pub(crate) fn sanitize_session_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            // Reserverade i Windows-filnamn, plus path-separatorer
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();
    // Kollapsa upprepade bindestreck/mellanslag och trimma kanterna
    let mut out = String::with_capacity(cleaned.len());
    let mut prev_sep = false;
    for c in cleaned.chars() {
        let is_sep = c == '-' || c == ' ';
        if is_sep {
            if !prev_sep && !out.is_empty() { out.push('-'); }
            prev_sep = true;
        } else {
            out.push(c);
            prev_sep = false;
        }
    }
    let out = out.trim_matches('-').chars().take(40).collect::<String>();
    let out = out.trim_matches('-').to_string();
    // Windows tillåter inte mappnamn som slutar på punkt
    let out = out.trim_end_matches('.').to_string();
    if out.is_empty() { None } else { Some(out) }
}

/// Döper om den senaste sessionsmappen genom att lägga till ett namn efter
/// tidsstämpeln: `inspelning-20260903-142233-ledningsgrupp`.
/// Tidsstämpeln behålls som prefix så sortering och datumparsning fortsätter fungera.
/// Uppdaterar recording_path så efterföljande uppspelning/transkribering hittar filen.
#[tauri::command]
pub(crate) fn rename_session(state: tauri::State<'_, AppState>, name: String) -> Result<String, String> {
    let recorder = state.inner().audio_recorder.lock()
        .map_err(|e| format!("Recorder-lås: {e}"))?;
    let mut path_guard = recorder.recording_path.lock()
        .map_err(|e| format!("Path-lås: {e}"))?;
    let current = path_guard.clone()
        .ok_or_else(|| "Ingen inspelning att döpa om".to_string())?;

    let Some(clean) = sanitize_session_name(&name) else {
        // Inget namn angivet — behåll mappen som den är.
        return Ok(current.to_string_lossy().into_owned());
    };

    let session_dir = current.parent()
        .ok_or_else(|| "Kunde inte hitta sessionsmappen".to_string())?;
    let old_name = session_dir.file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Ogiltigt mappnamn".to_string())?;
    let parent = session_dir.parent()
        .ok_or_else(|| "Kunde inte hitta överordnad mapp".to_string())?;

    // Bygg nytt namn: behåll allt fram till ev. tidigare suffix.
    let new_name = format!("{old_name}-{clean}");
    let new_dir = parent.join(&new_name);
    if new_dir.exists() {
        return Err(format!("Det finns redan en mapp som heter {new_name}"));
    }

    std::fs::rename(session_dir, &new_dir)
        .map_err(|e| format!("Kunde inte döpa om mappen: {e}"))?;

    let file_name = current.file_name()
        .ok_or_else(|| "Ogiltigt filnamn".to_string())?;
    let new_path = new_dir.join(file_name);
    *path_guard = Some(new_path.clone());
    log_line(&format!("rename_session: {} → {}", old_name, new_name));
    Ok(new_path.to_string_lossy().into_owned())
}


#[tauri::command]
pub(crate) async fn save_audio_file(app_handle: AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    use tauri_plugin_dialog::FilePath;

    // Streaming-flödet: hämta sökvägen till sessionsmappens recording.wav
    let src = state.inner().audio_recorder.lock().unwrap()
        .recording_path.lock().unwrap().clone()
        .ok_or_else(|| "Ingen inspelning att spara".to_string())?;

    if !src.exists() {
        return Err("Inspelningsfilen saknas på disk".to_string());
    }

    let file_path = app_handle.dialog()
        .file()
        .set_title("Spara som ny ljudfil")
        .set_file_name("inspelning.wav")
        .add_filter("WAV-fil", &["wav"])
        .blocking_save_file();

    match file_path {
        Some(path) => {
            let dest = match path {
                FilePath::Path(p) => p,
                _ => return Err("Ogiltigt filformat".to_string()),
            };
            std::fs::copy(&src, &dest)
                .map_err(|e| format!("Kunde inte spara filen: {e}"))?;
            Ok(())
        },
        None => Err("cancelled".to_string()),
    }
}

/// Vad som ska göras med en sessionsmapp för att få fram en spelbar `recording.wav`.
#[derive(Debug, PartialEq)]
enum SessionPlan {
    /// Färdig, redan mixad inspelning — öppna direkt.
    Ready(PathBuf),
    /// Råspår finns (avbruten inspelning): laga huvuden och mixa.
    Mix { mic: Option<PathBuf>, lb: Option<PathBuf>, comms: Option<PathBuf> },
}

pub(crate) fn non_empty_file(p: &std::path::Path) -> bool {
    p.is_file() && fs::metadata(p).map(|m| m.len() > 44).unwrap_or(false)
}

fn plan_session(dir: &std::path::Path) -> Result<SessionPlan, String> {
    let pick = |name: &str| {
        let p = dir.join(name);
        if non_empty_file(&p) { Some(p) } else { None }
    };
    let (mic, lb, comms) = (pick("mic.wav"), pick("lb_console.wav"), pick("lb_comms.wav"));
    let ready = pick("recording.wav");
    if mic.is_some() || lb.is_some() || comms.is_some() {
        // Råspår kvar = avbruten inspelning (en färdig fil kan vara ofullständig): mixa om.
        return Ok(SessionPlan::Mix { mic, lb, comms });
    }
    if let Some(r) = ready {
        // Normalfallet: råspåren raderades efter mixningen, bara recording.wav finns.
        return Ok(SessionPlan::Ready(r));
    }
    Err("Hittade ingen inspelning i mappen (varken recording.wav eller råspår).".to_string())
}

#[tauri::command]
pub(crate) async fn recover_session(
    state: tauri::State<'_, AppState>,
    session_dir: String,
) -> Result<String, String> {
    let dir = PathBuf::from(&session_dir);
    if !dir.is_dir() {
        return Err("Vald mapp existerar inte".to_string());
    }
    let recording = match plan_session(&dir)? {
        SessionPlan::Ready(path) => path,
        SessionPlan::Mix { mic, lb, comms } => {
            for p in [&mic, &lb, &comms].into_iter().flatten() {
                audio::repair_wav_header(p)?;
            }
            let recording = dir.join("recording.wav");
            audio::mix_session_to_wav(mic.as_deref(), lb.as_deref(), comms.as_deref(), &recording)?;
            recording
        }
    };
    // Sätt recording_path så save_audio_file kan användas direkt
    if let Ok(rec) = state.inner().audio_recorder.lock() {
        if let Ok(mut path) = rec.recording_path.lock() {
            *path = Some(recording.clone());
        }
    }
    Ok(recording.to_string_lossy().into_owned())
}

#[cfg(test)]
mod session_plan_tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("transkribera-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn touch(d: &std::path::Path, f: &str) {
        fs::write(d.join(f), vec![0u8; 100]).unwrap();
    }

    #[test]
    fn fardig_inspelning_oppnas_direkt() {
        let d = tmp("ready");
        touch(&d, "recording.wav");
        assert_eq!(plan_session(&d), Ok(SessionPlan::Ready(d.join("recording.wav"))));
    }

    #[test]
    fn avbruten_inspelning_mixas() {
        let d = tmp("raw");
        touch(&d, "mic.wav");
        touch(&d, "lb_console.wav");
        match plan_session(&d).unwrap() {
            SessionPlan::Mix { mic, lb, comms } => {
                assert!(mic.is_some() && lb.is_some() && comms.is_none());
            }
            other => panic!("väntade Mix, fick {other:?}"),
        }
    }

    #[test]
    fn rasparer_vinner_over_en_eventuellt_ofullstandig_fil() {
        let d = tmp("both");
        touch(&d, "recording.wav");
        touch(&d, "mic.wav");
        assert!(matches!(plan_session(&d), Ok(SessionPlan::Mix { .. })));
    }

    #[test]
    fn tom_mapp_ger_fel() {
        let d = tmp("empty");
        assert!(plan_session(&d).is_err());
    }
}

/// Kontrollerar att `dir` går att skapa och skriva till (t.ex. ej `C:\Program Files\`).
fn is_dir_writable(dir: &std::path::Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".write-test-{}", std::process::id()));
    match fs::write(&probe, b"") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Default-mapp för inspelningar = mappen där .exe ligger / Transkribera-Inspelningar.
/// På företagsdatorer är Documents ofta GP-redirected till UNC-nätverksdisk, så
/// Documents fungerar dåligt. Mappen där .exe körs ifrån är vanligen lokal SSD
/// (Downloads för portable .exe, %LOCALAPPDATA% för NSIS).
/// Om .exe-mappen är skrivskyddad (t.ex. MSI-installation i C:\Program Files\) faller vi
/// tillbaka till %LOCALAPPDATA%\com.patriksvensk.transcrptr\Transkribera-Inspelningar.
/// Ligger exe:n på en nätverksdisk (t.ex. ett skrivbord som omdirigerats till `\\server\…`)
/// används den lokala mappen i stället: inspelning direkt till nätverket blir långsam och kan
/// avbrytas om anslutningen försvinner.
///
/// Ändrat: mappen bredvid .exe används nu bara om den redan innehåller inspelningar
/// (bakåtkompatibilitet). Nya användare får den dedikerade, per-användare-mappen i
/// %LOCALAPPDATA%, så att mötesinspelningar inte hamnar i t.ex. Hämtade filer.
pub(crate) fn default_recording_dir(app_handle: &AppHandle) -> Result<PathBuf, String> {
    if let Some(exe_dir) = exe_dir() {
        let candidate = exe_dir.join("Transkribera-Inspelningar");
        if !is_network_path(&exe_dir) && has_sessions(&candidate) && is_dir_writable(&candidate) {
            return Ok(candidate);
        }
    }
    let base = app_handle.path().app_local_data_dir()
        .map_err(|e| format!("Kunde inte hämta app_local_data_dir: {e}"))?;
    Ok(base.join("Transkribera-Inspelningar"))
}

/// Mappen finns och innehåller minst en sessionsmapp.
fn has_sessions(dir: &Path) -> bool {
    fs::read_dir(dir).map(|rd| rd.flatten().any(|e| {
        e.path().is_dir() && is_session_folder(&e.file_name().to_string_lossy())
    })).unwrap_or(false)
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf()))
}

/// UNC-sökväg (`\\server\share`, även `\\?\UNC\…`). Ren strängkontroll, testbar på alla plattformar.
fn is_unc(path: &str) -> bool {
    let p = path.replace('/', "\\");
    if let Some(rest) = p.strip_prefix(r"\\?\") {
        return rest.get(..4).is_some_and(|h| h.eq_ignore_ascii_case("UNC\\"));
    }
    p.starts_with(r"\\") && !p.starts_with(r"\\.\")
}

/// Nätverkssökväg: UNC, eller (Windows) en enhetsbokstav som är en mappad nätverksenhet.
pub(crate) fn is_network_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    if is_unc(&s) {
        return true;
    }
    #[cfg(windows)]
    {
        let b = s.as_bytes();
        let b = if s.starts_with(r"\\?\") { &b[4..] } else { b };
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            #[link(name = "kernel32")]
            extern "system" {
                fn GetDriveTypeW(root: *const u16) -> u32;
            }
            let root: Vec<u16> = [b[0] as u16, b':' as u16, b'\\' as u16, 0].to_vec();
            const DRIVE_REMOTE: u32 = 4;
            return unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOTE;
        }
    }
    false
}

/// Öppnar en inspelningsmapp (`inspelning-…`) i Utforskaren. Bara riktiga sessionsmappar
/// tillåts, så gränssnittet kan inte öppna godtyckliga sökvägar.
#[tauri::command]
pub(crate) fn open_session_folder(app_handle: AppHandle, path: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let p = PathBuf::from(&path);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !p.is_dir() || !is_session_folder(&name) {
        return Err("Inte en inspelningsmapp.".to_string());
    }
    app_handle.opener().open_path(path, None::<&str>).map_err(|e| format!("Kunde inte öppna mappen: {e}"))
}

/// För varningen i inställningarna: ligger den valda mappen på nätverket?
#[tauri::command]
pub(crate) fn is_network_folder(path: String) -> bool {
    is_network_path(Path::new(&path))
}

/// Den gamla standardmappen bredvid exe:n, om exe:n ligger på nätverket och mappen redan har
/// inspelningar. Gränssnittet berättar då att nya inspelningar hamnar lokalt.
#[tauri::command]
pub(crate) fn legacy_network_recording_dir() -> Option<String> {
    let dir = exe_dir()?;
    if !is_network_path(&dir) {
        return None;
    }
    let old = dir.join("Transkribera-Inspelningar");
    let has_sessions = fs::read_dir(&old).ok()?.flatten().any(|e| {
        e.path().is_dir() && is_session_folder(&e.file_name().to_string_lossy())
    });
    has_sessions.then(|| old.to_string_lossy().into_owned())
}

#[tauri::command]
pub(crate) async fn get_default_recording_dir(app_handle: AppHandle) -> Result<String, String> {
    let dir = default_recording_dir(&app_handle)?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Kunde inte skapa standardmapp: {e}"))?;
    Ok(dir.to_string_lossy().into_owned())
}

pub(crate) fn get_dir_size(path: &PathBuf) -> u64 {
    let mut size = 0;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            // F5: undvik panik vid TOCTOU/behörighetsfel — hoppa över filer vi inte kan läsa.
            let Ok(metadata) = entry.metadata() else { continue; };
            if metadata.is_dir() {
                size += get_dir_size(&entry.path());
            } else {
                size += metadata.len();
            }
        }
    }
    size
}

pub(crate) fn is_session_folder(name: &str) -> bool {
    name.starts_with("inspelning-") || name.starts_with("recording-")
}

/// En tidigare inspelning i inspelningsmappen (för listan "Senaste inspelningar").
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecordingInfo {
    pub(crate) path: String,
    /// Namnet användaren gav inspelningen, annars tomt.
    pub(crate) label: String,
    /// Lokal tid, "2026-11-06T13:43:18" (läses av `new Date(...)` som lokal tid).
    pub(crate) started: String,
    /// recording.wav finns och kan öppnas direkt.
    pub(crate) has_ready: bool,
    /// Råspår finns men ingen färdig recording.wav — avbruten inspelning som kan återställas.
    pub(crate) recoverable: bool,
    /// Har transkriberats (markör eller sparat transkript).
    pub(crate) transcribed: bool,
    pub(crate) size_bytes: u64,
}

/// Tolkar `inspelning-20260906-134318[-namn]` → ("2026-09-06T13:43:18", "namn").
pub(crate) fn parse_session_name(name: &str) -> Option<(String, String)> {
    let rest = name.strip_prefix("inspelning-").or_else(|| name.strip_prefix("recording-"))?;
    let mut it = rest.splitn(3, '-');
    let (d, t) = (it.next()?, it.next()?);
    if d.len() != 8 || t.len() != 6 || !d.bytes().all(|b| b.is_ascii_digit()) || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let iso = format!("{}-{}-{}T{}:{}:{}", &d[0..4], &d[4..6], &d[6..8], &t[0..2], &t[2..4], &t[4..6]);
    Some((iso, it.next().unwrap_or("").to_string()))
}

/// Listar tidigare inspelningar (nyast först, högst 30) i inspelningsmappen.
#[tauri::command]
pub(crate) async fn list_recordings(
    app_handle: AppHandle,
    recording_dir: Option<String>,
) -> Result<Vec<RecordingInfo>, String> {
    let base = match recording_dir.as_deref() {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => default_recording_dir(&app_handle)?,
    };
    let Ok(rd) = fs::read_dir(&base) else { return Ok(vec![]) };
    let mut out: Vec<RecordingInfo> = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if !p.is_dir() || !is_session_folder(&name) {
            continue;
        }
        let has_ready = non_empty_file(&p.join("recording.wav"));
        let has_parts = ["mic.wav", "lb_console.wav", "lb_comms.wav"].iter().any(|f| non_empty_file(&p.join(f)));
        if !has_ready && !has_parts {
            continue;
        }
        let (started, label) = parse_session_name(&name).unwrap_or_else(|| {
            let t = entry.metadata().and_then(|m| m.modified()).ok()
                .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%dT%H:%M:%S").to_string())
                .unwrap_or_default();
            (t, name.clone())
        });
        out.push(RecordingInfo {
            path: p.to_string_lossy().into_owned(),
            label,
            started,
            has_ready,
            recoverable: !has_ready && has_parts,
            transcribed: p.join(TRANSCRIBED_MARKER).exists() || p.join(crate::library::TRANSCRIPT_FILE).exists(),
            size_bytes: get_dir_size(&p),
        });
    }
    out.sort_by(|a, b| b.started.cmp(&a.started));
    out.truncate(30);
    Ok(out)
}

#[cfg(test)]
mod recordings_tests {
    use super::parse_session_name;

    #[test]
    fn tolkar_mappnamn() {
        assert_eq!(
            parse_session_name("inspelning-20261106-134318"),
            Some(("2026-11-06T13:43:18".into(), "".into()))
        );
        assert_eq!(
            parse_session_name("inspelning-20260903-142233-ledningsgrupp-vecka-3"),
            Some(("2026-09-03T14:22:33".into(), "ledningsgrupp-vecka-3".into()))
        );
        assert_eq!(parse_session_name("annat"), None);
        assert_eq!(parse_session_name("inspelning-xx-yy"), None);
    }
}

#[derive(Serialize)]
pub(crate) struct RecordingsSummary {
    count: usize,
    total_bytes: u64,
}

/// Räknar sessionsmappar (inspelning-* / recording-*) i en mapp och deras totala storlek.
/// Används av settings (diskanvändning) och som förhandsbesked före radering.
#[tauri::command]
pub(crate) async fn count_recordings(dir: String) -> Result<RecordingsSummary, String> {
    let base = PathBuf::from(&dir);
    if !base.is_dir() {
        return Ok(RecordingsSummary { count: 0, total_bytes: 0 });
    }
    let mut count = 0;
    let mut total = 0u64;
    for entry in fs::read_dir(&base).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if is_session_folder(name) {
                    count += 1;
                    total += get_dir_size(&path);
                }
            }
        }
    }
    Ok(RecordingsSummary { count, total_bytes: total })
}

/// Raderar ALLA sessionsmappar (inspelning-* / recording-*) i den givna mappen.
/// Säkerhet: rör ENDAST mappar med rätt prefix — aldrig själva mappen eller andra
/// filer (recordingDir kan peka på t.ex. Downloads). Returnerar antal raderade.
#[tauri::command]
pub(crate) async fn delete_all_recordings(dir: String) -> Result<usize, String> {
    let base = PathBuf::from(&dir);
    if !base.is_dir() {
        return Err("Inspelningsmappen finns inte".to_string());
    }
    let mut deleted = 0;
    for entry in fs::read_dir(&base).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if is_session_folder(name) {
                    fs::remove_dir_all(&path)
                        .map_err(|e| format!("Kunde inte radera {}: {e}", path.display()))?;
                    deleted += 1;
                }
            }
        }
    }
    Ok(deleted)
}

// ─────────────────────────────────────────────────────────────────────────────
// Gallring: inspelningar som har transkriberats raderas automatiskt efter ett antal dagar.
// Inspelningar som inte har transkriberats raderas aldrig automatiskt (de räknas och
// visas som en påminnelse i stället). Åldern tas från mappnamnet, inte filens ändringstid.
// ─────────────────────────────────────────────────────────────────────────────

/// Markörfil i sessionsmappen: skrivs efter en lyckad transkribering.
pub(crate) const TRANSCRIBED_MARKER: &str = ".transkriberad";

/// Skriver markören om `audio_path` ligger direkt i en sessionsmapp (inte för importerade filer).
pub(crate) fn mark_transcribed(audio_path: &Path) {
    let Some(dir) = audio_path.parent() else { return };
    let is_session = dir.file_name().and_then(|n| n.to_str()).is_some_and(is_session_folder);
    if is_session {
        if let Err(e) = fs::write(dir.join(TRANSCRIBED_MARKER), b"") {
            log_line(&format!("gallring: kunde inte markera som transkriberad: {e}"));
        }
    }
}

/// Startdatum ur mappnamnet (`inspelning-20261106-134318[-namn]`).
fn session_started(name: &str) -> Option<chrono::NaiveDateTime> {
    let (iso, _) = parse_session_name(name)?;
    chrono::NaiveDateTime::parse_from_str(&iso, "%Y-%m-%dT%H:%M:%S").ok()
}

/// Vad gallringen gör med en session.
#[derive(Debug, PartialEq, Clone, Copy)]
pub(crate) enum PurgeAction {
    /// Hela mappen raderas (text och ljud).
    DeleteAll,
    /// Bara ljudfilerna raderas; transkriptet ligger kvar i biblioteket.
    DeleteAudio,
}

/// Sessionens läge, som underlag för gallringen.
#[derive(Debug, Clone)]
pub(crate) struct SessionState {
    pub(crate) name: String,
    /// Transkriberingen lyckades (markör eller sparat transkript).
    pub(crate) transcribed: bool,
    /// Transkriptet finns sparat i mappen (transkript.json).
    pub(crate) has_transcript: bool,
    /// Någon ljudfil finns kvar.
    pub(crate) has_audio: bool,
}

/// Bestämmer gallringen. `audio_days`: ljud i transkriberade inspelningar; `text_days`: hela
/// inspelningen inklusive transkript. 0 = aldrig. Returnerar (åtgärder, antal gamla som inte är
/// transkriberade). Otranskriberade raderas aldrig; mappar med otolkbara namn rörs aldrig.
/// Inspelningar som transkriberades före biblioteket (markör men inget transkript) raderas helt
/// när ljudet gallras, som tidigare: det finns ingen text att spara.
pub(crate) fn purge_plan(
    sessions: &[SessionState],
    now: chrono::NaiveDateTime,
    audio_days: u32,
    text_days: u32,
) -> (Vec<(String, PurgeAction)>, usize) {
    let older = |started: chrono::NaiveDateTime, days: u32| {
        days > 0 && now - started >= chrono::Duration::days(days as i64)
    };
    let mut actions = Vec::new();
    let mut untranscribed_old = 0;
    for s in sessions {
        let Some(started) = session_started(&s.name) else { continue };
        if s.has_transcript && older(started, text_days) {
            actions.push((s.name.clone(), PurgeAction::DeleteAll));
        } else if older(started, audio_days) {
            if !s.transcribed {
                untranscribed_old += 1;
            } else if !s.has_transcript {
                actions.push((s.name.clone(), PurgeAction::DeleteAll));
            } else if s.has_audio {
                actions.push((s.name.clone(), PurgeAction::DeleteAudio));
            }
        }
    }
    (actions, untranscribed_old)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PurgeSummary {
    /// Inspelningar som raderades helt.
    pub(crate) deleted: usize,
    /// Inspelningar där bara ljudet raderades (texten finns kvar).
    pub(crate) audio_deleted: usize,
    pub(crate) deleted_bytes: u64,
    /// Inspelningar äldre än gränsen som inte har transkriberats (sparas).
    pub(crate) untranscribed_old: usize,
}

pub(crate) fn session_state(dir: &Path, name: String) -> SessionState {
    let has_transcript = dir.join(crate::library::TRANSCRIPT_FILE).is_file();
    SessionState {
        transcribed: has_transcript || dir.join(TRANSCRIBED_MARKER).exists(),
        has_transcript,
        has_audio: crate::library::has_any_audio(dir),
        name,
    }
}

/// Gallrar inspelningsmappen: ljud efter `days` dagar, hela inspelningen efter `text_days`.
#[tauri::command]
pub(crate) async fn purge_recordings(
    app_handle: AppHandle,
    recording_dir: Option<String>,
    days: u32,
    text_days: Option<u32>,
) -> Result<PurgeSummary, String> {
    let base = resolve_base(&app_handle, recording_dir.as_deref())?;
    let text_days = text_days.unwrap_or(0);
    let mut summary = PurgeSummary { deleted: 0, audio_deleted: 0, deleted_bytes: 0, untranscribed_old: 0 };
    let Ok(rd) = fs::read_dir(&base) else { return Ok(summary) };
    let sessions: Vec<SessionState> = rd.flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| is_session_folder(n))
        .map(|n| session_state(&base.join(&n), n))
        .collect();
    let (actions, untranscribed_old) = purge_plan(&sessions, chrono::Local::now().naive_local(), days, text_days);
    summary.untranscribed_old = untranscribed_old;
    for (name, action) in actions {
        let target = match validate_recording_path(&base, &base.join(&name)) {
            Ok(t) => t,
            Err(e) => { log_line(&format!("gallring: hoppar över en mapp: {e}")); continue; }
        };
        match action {
            PurgeAction::DeleteAll => {
                let bytes = get_dir_size(&target);
                match fs::remove_dir_all(&target) {
                    Ok(()) => { summary.deleted += 1; summary.deleted_bytes += bytes; }
                    Err(e) => log_line(&format!("gallring: kunde inte radera en inspelning: {e}")),
                }
            }
            PurgeAction::DeleteAudio => match crate::library::delete_audio_files(&target) {
                Ok(bytes) => { summary.audio_deleted += 1; summary.deleted_bytes += bytes; }
                Err(e) => log_line(&format!("gallring: kunde inte radera ljud: {e}")),
            },
        }
    }
    // Bara antal och storlek loggas: mappnamn kan avslöja vad mötet handlade om.
    log_line(&format!(
        "gallring: ljud {} d, text {} d: raderade {} helt och ljudet i {} ({} MB), {} gamla otranskriberade sparas",
        days, text_days, summary.deleted, summary.audio_deleted,
        summary.deleted_bytes / 1_048_576, summary.untranscribed_old
    ));
    Ok(summary)
}

/// Inspelningsmappen: användarens val, annars standardmappen.
pub(crate) fn resolve_base(app_handle: &AppHandle, recording_dir: Option<&str>) -> Result<PathBuf, String> {
    match recording_dir {
        Some(p) if !p.is_empty() => Ok(PathBuf::from(p)),
        _ => default_recording_dir(app_handle),
    }
}

#[cfg(test)]
mod purge_tests {
    use super::*;

    fn at(s: &str) -> chrono::NaiveDateTime {
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").unwrap()
    }
    fn st(name: &str, transcribed: bool, has_transcript: bool, has_audio: bool) -> SessionState {
        SessionState { name: name.to_string(), transcribed, has_transcript, has_audio }
    }
    const NOW: &str = "2026-12-21T12:00:00";

    #[test]
    fn gammalt_ljud_raderas_men_texten_sparas() {
        let s = [st("inspelning-20261201-090000", true, true, true), st("inspelning-20261220-090000", true, true, true)];
        let (a, old) = purge_plan(&s, at(NOW), 7, 0);
        assert_eq!(a, vec![("inspelning-20261201-090000".to_string(), PurgeAction::DeleteAudio)]);
        assert_eq!(old, 0);
    }

    #[test]
    fn utan_ljud_kvar_gors_inget() {
        let (a, _) = purge_plan(&[st("inspelning-20261201-090000", true, true, false)], at(NOW), 7, 0);
        assert!(a.is_empty());
    }

    #[test]
    fn aldre_markor_utan_transkript_raderas_helt() {
        let (a, _) = purge_plan(&[st("inspelning-20261201-090000", true, false, true)], at(NOW), 7, 0);
        assert_eq!(a, vec![("inspelning-20261201-090000".to_string(), PurgeAction::DeleteAll)]);
    }

    #[test]
    fn texten_raderas_efter_sin_egen_grans() {
        let s = [st("inspelning-20260101-090000", true, true, false), st("inspelning-20261201-090000", true, true, false)];
        let (a, _) = purge_plan(&s, at(NOW), 7, 90);
        assert_eq!(a, vec![("inspelning-20260101-090000".to_string(), PurgeAction::DeleteAll)]);
    }

    #[test]
    fn otranskriberade_raderas_aldrig_men_raknas() {
        let (a, old) = purge_plan(&[st("inspelning-20261101-090000", false, false, true)], at(NOW), 7, 30);
        assert!(a.is_empty());
        assert_eq!(old, 1);
    }

    #[test]
    fn noll_dagar_betyder_aldrig() {
        let (a, old) = purge_plan(&[st("inspelning-20200101-000000", true, true, true)], at(NOW), 0, 0);
        assert!(a.is_empty() && old == 0);
    }

    #[test]
    fn otolkbara_namn_rors_inte() {
        let s = [st("inspelning-gammal", true, true, true), st("recording-x", true, false, true)];
        let (a, old) = purge_plan(&s, at(NOW), 1, 1);
        assert!(a.is_empty() && old == 0);
    }

    #[test]
    fn exakt_pa_gransen_raderas() {
        let (a, _) = purge_plan(&[st("inspelning-20261214-120000", true, true, true)], at(NOW), 7, 0);
        assert_eq!(a.len(), 1);
    }

    #[test]
    fn markor_skrivs_bara_i_sessionsmapp() {
        let root = std::env::temp_dir().join(format!("transkribera-gallring-{}", std::process::id()));
        let sess_dir = root.join("inspelning-20261221-100000");
        fs::create_dir_all(&sess_dir).unwrap();
        mark_transcribed(&sess_dir.join("recording.wav"));
        assert!(sess_dir.join(TRANSCRIBED_MARKER).exists());
        mark_transcribed(&root.join("importerad.mp3"));
        assert!(!root.join(TRANSCRIBED_MARKER).exists());
        let _ = fs::remove_dir_all(&root);
    }
}

/// Kontrollerar att `path` är en inspelningsmapp som ligger DIREKT i `base`.
/// Skyddar mot att något annat än en inspelning raderas (t.ex. `..` eller en annan mapp).
pub(crate) fn validate_recording_path(base: &Path, path: &Path) -> Result<PathBuf, String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !is_session_folder(name) || !path.is_dir() {
        return Err("Det här är ingen inspelningsmapp.".to_string());
    }
    let base_c = base.canonicalize().map_err(|e| format!("Inspelningsmappen hittas inte: {e}"))?;
    let path_c = path.canonicalize().map_err(|e| format!("Inspelningen hittas inte: {e}"))?;
    if path_c.parent() != Some(base_c.as_path()) {
        return Err("Inspelningen ligger inte i inspelningsmappen.".to_string());
    }
    Ok(path_c)
}

/// Raderar en enskild inspelning (hela mappen: ljudfiler och transkript).
#[tauri::command]
pub(crate) async fn delete_recording(
    app_handle: AppHandle,
    recording_dir: Option<String>,
    path: String,
) -> Result<(), String> {
    let base = match recording_dir.as_deref() {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => default_recording_dir(&app_handle)?,
    };
    let target = validate_recording_path(&base, Path::new(&path))?;
    fs::remove_dir_all(&target).map_err(|e| format!("Kunde inte radera inspelningen: {e}"))?;
    log_line(&format!("delete_recording: raderade {}", target.display()));
    Ok(())
}

#[tauri::command]
pub(crate) async fn get_disk_info(app_handle: AppHandle) -> Result<DiskInfo, String> {
    let app_data_dir = app_handle.path().app_data_dir().map_err(|e| e.to_string())?;
    let models_dir = app_data_dir.join("models");
    let models_dir_size = get_dir_size(&models_dir);

    let disks = Disks::new_with_refreshed_list();
    
    // Find the disk where app data is located
    // For simplicity on macOS/Windows, we look for the disk that contains the app data dir.
    // On Windows it might be C:, on macOS typically /
    let disk = disks.iter().find(|d| {
        app_data_dir.starts_with(d.mount_point())
    }).or_else(|| disks.get(0));

    if let Some(d) = disk {
        Ok(DiskInfo {
            total_space: d.total_space(),
            available_space: d.available_space(),
            models_dir_size,
        })
    } else {
        Err("Could not get disk info".to_string())
    }
}

/// Nollställer valda delar av applikationen.
/// På Windows kan `models/runtime/onnxruntime-*.dll` vara låst i minnet om Pianissimo redan
/// körts i samma session — vi raderar därför varje underkatalog/fil i `models/` var för sig
/// och ignorerar ev. lås på `runtime/`.
#[tauri::command]
pub(crate) async fn reset_application(
    app_handle: AppHandle,
    state: tauri::State<'_, AppState>,
    delete_models: bool,
    delete_vocab: bool,
    delete_recordings: bool,
    delete_logs: bool,
    recording_dir: Option<String>,
) -> Result<(), String> {
    if let Ok(rec) = state.inner().audio_recorder.lock() {
        if let Ok(mut p) = rec.recording_path.lock() {
            *p = None;
        }
    }

    let app_data_dir = app_handle.path().app_data_dir().map_err(|e| e.to_string())?;

    if delete_models {
        let models_dir = app_data_dir.join("models");
        if let Ok(entries) = fs::read_dir(&models_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if path.is_dir() {
                    if name == "runtime" {
                        let _ = fs::remove_dir_all(&path);
                    } else {
                        fs::remove_dir_all(&path)
                            .map_err(|e| format!("Kunde inte radera modellen {name}: {e}"))?;
                    }
                } else {
                    fs::remove_file(&path)
                        .map_err(|e| format!("Kunde inte radera modellfilen {name}: {e}"))?;
                }
            }
        }
    }

    if delete_vocab {
        let _ = fs::remove_file(app_data_dir.join("ordlistor.json"));
        let _ = fs::remove_file(app_data_dir.join("ordlistor.json.skadad"));
        let _ = fs::remove_file(app_data_dir.join("ordlistor.json.tmp"));
    }

    if delete_recordings {
        let base = match recording_dir.as_deref() {
            Some(p) if !p.is_empty() => PathBuf::from(p),
            _ => default_recording_dir(&app_handle)?,
        };
        if base.is_dir() {
            let _ = delete_all_recordings(base.to_string_lossy().into_owned()).await?;
        }
    }

    if delete_logs {
        crate::logging::clear_logs(&app_handle);
    } else {
        log_line(&format!(
            "reset_application: models={delete_models}, vocab={delete_vocab}, recordings={delete_recordings}"
        ));
    }

    Ok(())
}


#[cfg(test)]
mod delete_recording_tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("transkribera-del-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn godkanner_inspelning_direkt_i_mappen() {
        let base = tmp("ok");
        let rec = base.join("inspelning-20261112-145058-test");
        fs::create_dir_all(&rec).unwrap();
        assert!(validate_recording_path(&base, &rec).is_ok());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn nekar_andra_mappar_och_andra_platser() {
        let base = tmp("nej");
        let other = base.join("Dokument");
        fs::create_dir_all(&other).unwrap();
        assert!(validate_recording_path(&base, &other).is_err(), "fel prefix");
        assert!(validate_recording_path(&base, &base).is_err(), "själva basmappen");

        // Rätt namn men i en undermapp, eller i en helt annan mapp.
        let nested = other.join("inspelning-20261112-145058");
        fs::create_dir_all(&nested).unwrap();
        assert!(validate_recording_path(&base, &nested).is_err(), "undermapp");
        let elsewhere = tmp("annan");
        let rec2 = elsewhere.join("inspelning-20261112-145058");
        fs::create_dir_all(&rec2).unwrap();
        assert!(validate_recording_path(&base, &rec2).is_err(), "annan bas");
        // Sökväg med .. som pekar ut ur basmappen
        let sneaky = base.join("inspelning-20261112-145058").join("..").join("Dokument");
        assert!(validate_recording_path(&base, &sneaky).is_err());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&elsewhere);
    }
}

#[cfg(test)]
mod network_path_tests {
    use super::is_unc;

    #[test]
    fn unc_kanns_igen() {
        assert!(is_unc(r"\\jkp.ltjkpg.se\gem\Home03\lunte\Skrivbord"));
        assert!(is_unc(r"\\?\UNC\server\share\mapp"));
        assert!(is_unc("//server/share"));
    }

    #[test]
    fn lokala_sokvagar_ar_inte_unc() {
        assert!(!is_unc(r"C:\Users\lunte\Downloads"));
        assert!(!is_unc(r"\\?\C:\Users\lunte"));
        assert!(!is_unc(r"\\.\pipe\x"));
        assert!(!is_unc("/Users/patrik"));
    }
}
