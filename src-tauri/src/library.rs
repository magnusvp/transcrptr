//! Biblioteket: inspelningar med sparat transkript, metadata (titel, grupp) och ljud.
//!
//! Allt ligger i sessionsmappen (`inspelning-ÅÅÅÅMMDD-TTMMSS[-namn]`):
//! - `recording.wav` (egen inspelning) eller `ljud.<ext>` (importerad fil) — kan gallras bort
//! - `transkript.json` — segment, talarnamn; skrivs av gränssnittet efter transkribering/redigering
//! - `meta.json` — titel, grupp, källa
//! - `.transkriberad` — markör (se session.rs)
//!
//! Grupper är bara en etikett i `meta.json`; inga filer flyttas.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::log_line;
use crate::session::{
    get_dir_size, is_session_folder, non_empty_file, parse_session_name, resolve_base,
    sanitize_session_name, validate_recording_path, TRANSCRIBED_MARKER,
};

pub(crate) const TRANSCRIPT_FILE: &str = "transkript.json";
pub(crate) const META_FILE: &str = "meta.json";
const IMPORT_AUDIO_STEM: &str = "ljud";
const RAW_TRACKS: [&str; 3] = ["mic.wav", "lb_console.wav", "lb_comms.wav"];

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Meta {
    pub(crate) title: String,
    pub(crate) group: String,
    /// "inspelning" eller "import".
    pub(crate) source: String,
    /// Importerade filer: ursprungligt filnamn (inte sökväg).
    pub(crate) original_name: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LibraryItem {
    pub(crate) path: String,
    pub(crate) title: String,
    pub(crate) group: String,
    pub(crate) source: String,
    /// Lokal tid "2026-11-06T13:43:18", från mappnamnet.
    pub(crate) started: String,
    /// Spelbar ljudfil (recording.wav eller ljud.<ext>), om den finns kvar.
    pub(crate) audio_path: Option<String>,
    pub(crate) transcribed: bool,
    pub(crate) has_transcript: bool,
    /// Avbruten inspelning: råspår men ingen färdig ljudfil.
    pub(crate) recoverable: bool,
    pub(crate) size_bytes: u64,
}

/// Spelbar ljudfil i sessionsmappen.
pub(crate) fn audio_file(dir: &Path) -> Option<PathBuf> {
    let rec = dir.join("recording.wav");
    if non_empty_file(&rec) {
        return Some(rec);
    }
    fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.is_file() && p.file_stem().and_then(|s| s.to_str()) == Some(IMPORT_AUDIO_STEM)
    })
}

/// Finns någon ljudfil (färdig, importerad eller råspår)?
pub(crate) fn has_any_audio(dir: &Path) -> bool {
    audio_file(dir).is_some()
        || RAW_TRACKS.iter().any(|f| non_empty_file(&dir.join(f)))
        || dir.join("spar").is_dir()
}

/// Raderar alla ljudfiler i sessionsmappen men behåller transkript och metadata.
/// Returnerar antal raderade byte.
pub(crate) fn delete_audio_files(dir: &Path) -> Result<u64, String> {
    let mut bytes = 0u64;
    let mut targets: Vec<PathBuf> = RAW_TRACKS.iter().map(|f| dir.join(f)).collect();
    targets.push(dir.join("recording.wav"));
    if let Some(a) = audio_file(dir) {
        targets.push(a);
    }
    for t in targets {
        if t.is_file() {
            bytes += fs::metadata(&t).map(|m| m.len()).unwrap_or(0);
            fs::remove_file(&t).map_err(|e| format!("Kunde inte radera ljudfilen: {e}"))?;
        }
    }
    let spar = dir.join("spar");
    if spar.is_dir() {
        bytes += get_dir_size(&spar);
        fs::remove_dir_all(&spar).map_err(|e| format!("Kunde inte radera råspåren: {e}"))?;
    }
    Ok(bytes)
}

pub(crate) fn read_meta(dir: &Path) -> Meta {
    fs::read(dir.join(META_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Skriver atomärt (tmp + rename), så att en krasch inte lämnar en halv JSON-fil.
fn write_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    fs::write(&tmp, bytes).map_err(|e| format!("Kunde inte spara: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("Kunde inte spara: {e}"))
}

fn item_for(dir: &Path) -> Option<LibraryItem> {
    let name = dir.file_name()?.to_str()?.to_string();
    if !is_session_folder(&name) {
        return None;
    }
    let (started, label) = parse_session_name(&name).unwrap_or_default();
    let meta = read_meta(dir);
    let audio = audio_file(dir);
    let has_transcript = dir.join(TRANSCRIPT_FILE).is_file();
    let has_raw = RAW_TRACKS.iter().any(|f| non_empty_file(&dir.join(f)));
    if audio.is_none() && !has_transcript && !has_raw {
        return None; // tom eller trasig mapp
    }
    let title = if !meta.title.is_empty() {
        meta.title.clone()
    } else if !label.is_empty() {
        label.replace('-', " ")
    } else {
        String::new()
    };
    Some(LibraryItem {
        path: dir.to_string_lossy().into_owned(),
        title,
        group: meta.group,
        source: if meta.source.is_empty() { "inspelning".into() } else { meta.source },
        started,
        audio_path: audio.map(|p| p.to_string_lossy().into_owned()),
        transcribed: has_transcript || dir.join(TRANSCRIBED_MARKER).exists(),
        has_transcript,
        recoverable: has_raw && !has_transcript,
        size_bytes: get_dir_size(&dir.to_path_buf()),
    })
}

/// Alla inspelningar i inspelningsmappen, nyast först.
#[tauri::command]
pub(crate) async fn library_list(app_handle: AppHandle, recording_dir: Option<String>) -> Result<Vec<LibraryItem>, String> {
    let base = resolve_base(&app_handle, recording_dir.as_deref())?;
    let Ok(rd) = fs::read_dir(&base) else { return Ok(vec![]) };
    let mut items: Vec<LibraryItem> = rd.flatten().filter(|e| e.path().is_dir()).filter_map(|e| item_for(&e.path())).collect();
    items.sort_by(|a, b| b.started.cmp(&a.started).then_with(|| b.path.cmp(&a.path)));
    Ok(items)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LibraryEntry {
    item: LibraryItem,
    /// Det sparade transkriptet (fritt JSON-objekt från gränssnittet), om det finns.
    transcript: Option<serde_json::Value>,
}

fn checked(app_handle: &AppHandle, recording_dir: Option<&str>, path: &str) -> Result<PathBuf, String> {
    let base = resolve_base(app_handle, recording_dir)?;
    validate_recording_path(&base, Path::new(path))
}

#[tauri::command]
pub(crate) async fn library_load(app_handle: AppHandle, recording_dir: Option<String>, path: String) -> Result<LibraryEntry, String> {
    let dir = checked(&app_handle, recording_dir.as_deref(), &path)?;
    let item = item_for(&dir).ok_or("Inspelningen är tom.")?;
    let transcript = fs::read(dir.join(TRANSCRIPT_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
    Ok(LibraryEntry { item, transcript })
}

/// Sparar transkriptet (efter transkribering och vid redigering).
#[tauri::command]
pub(crate) async fn library_save_transcript(
    app_handle: AppHandle,
    recording_dir: Option<String>,
    path: String,
    transcript: serde_json::Value,
) -> Result<(), String> {
    let dir = checked(&app_handle, recording_dir.as_deref(), &path)?;
    write_json(&dir.join(TRANSCRIPT_FILE), &transcript)?;
    let _ = fs::write(dir.join(TRANSCRIBED_MARKER), b"");
    Ok(())
}

/// Ändrar titel och/eller grupp. `None` lämnar fältet orört.
#[tauri::command]
pub(crate) async fn library_set_meta(
    app_handle: AppHandle,
    recording_dir: Option<String>,
    path: String,
    title: Option<String>,
    group: Option<String>,
) -> Result<(), String> {
    let dir = checked(&app_handle, recording_dir.as_deref(), &path)?;
    let mut meta = read_meta(&dir);
    if let Some(t) = title { meta.title = t.trim().chars().take(120).collect(); }
    if let Some(g) = group { meta.group = g.trim().chars().take(60).collect(); }
    write_json(&dir.join(META_FILE), &meta)
}

/// Raderar bara ljudet. Kräver ett sparat transkript, annars försvinner allt innehåll.
#[tauri::command]
pub(crate) async fn library_delete_audio(app_handle: AppHandle, recording_dir: Option<String>, path: String) -> Result<(), String> {
    let dir = checked(&app_handle, recording_dir.as_deref(), &path)?;
    if !dir.join(TRANSCRIPT_FILE).is_file() {
        return Err("Inspelningen har inget sparat transkript. Transkribera den först, eller radera hela inspelningen.".into());
    }
    let bytes = delete_audio_files(&dir)?;
    log_line(&format!("bibliotek: ljud raderat ({} MB)", bytes / 1_048_576));
    Ok(())
}

/// Mappnamn för en importerad fil: tidsstämpel nu + rensat filnamn.
fn import_folder_name(now: chrono::NaiveDateTime, original: &str) -> String {
    let stem = Path::new(original).file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let stamp = now.format("%Y%m%d-%H%M%S");
    match sanitize_session_name(stem) {
        Some(n) => format!("inspelning-{stamp}-{n}"),
        None => format!("inspelning-{stamp}"),
    }
}

/// Kopierar en importerad ljudfil till en ny sessionsmapp och returnerar den nya ljudfilens
/// sökväg. Originalet rörs inte. Kopian gallras som en vanlig inspelning.
#[tauri::command]
pub(crate) async fn library_import(app_handle: AppHandle, recording_dir: Option<String>, src_path: String) -> Result<String, String> {
    let base = resolve_base(&app_handle, recording_dir.as_deref())?;
    tokio::task::spawn_blocking(move || -> Result<String, String> {
        let src = PathBuf::from(&src_path);
        if !src.is_file() {
            return Err("Filen hittas inte.".into());
        }
        let original = src.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("wav").to_ascii_lowercase();
        let name = import_folder_name(chrono::Local::now().naive_local(), &original);
        let mut dir = base.join(&name);
        let mut n = 2;
        while dir.exists() {
            dir = base.join(format!("{name}-{n}"));
            n += 1;
        }
        fs::create_dir_all(&dir).map_err(|e| format!("Kunde inte skapa mappen: {e}"))?;
        let dst = dir.join(format!("{IMPORT_AUDIO_STEM}.{ext}"));
        if let Err(e) = fs::copy(&src, &dst) {
            let _ = fs::remove_dir_all(&dir);
            return Err(format!("Kunde inte kopiera filen: {e}"));
        }
        let title = Path::new(&original).file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        write_json(&dir.join(META_FILE), &Meta { title, group: String::new(), source: "import".into(), original_name: original })?;
        log_line("bibliotek: fil importerad");
        Ok(dst.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("transkribera-bibl-{name}-{}", std::process::id())).join("inspelning-20261221-100000-mote");
        let _ = fs::remove_dir_all(d.parent().unwrap());
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn wav(p: &Path) { fs::write(p, vec![0u8; 100]).unwrap(); }

    #[test]
    fn importerad_ljudfil_hittas() {
        let d = tmp("ljud");
        wav(&d.join("ljud.mp3"));
        assert_eq!(audio_file(&d), Some(d.join("ljud.mp3")));
        let _ = fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn radera_ljud_behaller_text_och_meta() {
        let d = tmp("radera");
        wav(&d.join("recording.wav"));
        fs::create_dir_all(d.join("spar")).unwrap();
        wav(&d.join("spar").join("mic.wav"));
        fs::write(d.join(TRANSCRIPT_FILE), b"{}").unwrap();
        fs::write(d.join(META_FILE), b"{}").unwrap();
        assert!(delete_audio_files(&d).unwrap() > 0);
        assert!(!has_any_audio(&d));
        assert!(d.join(TRANSCRIPT_FILE).exists() && d.join(META_FILE).exists());
        let _ = fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn post_med_bara_text_visas_och_titel_fran_mappnamn() {
        let d = tmp("post");
        fs::write(d.join(TRANSCRIPT_FILE), b"{}").unwrap();
        let it = item_for(&d).unwrap();
        assert_eq!(it.title, "mote");
        assert!(it.audio_path.is_none() && it.has_transcript && it.transcribed);
        let _ = fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn tom_mapp_visas_inte() {
        let d = tmp("tom");
        assert!(item_for(&d).is_none());
        let _ = fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn meta_tal_saknade_falt() {
        let d = tmp("meta");
        fs::write(d.join(META_FILE), br#"{"group":"Kund A"}"#).unwrap();
        assert_eq!(read_meta(&d).group, "Kund A");
        let _ = fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn importnamn() {
        let now = chrono::NaiveDateTime::parse_from_str("2026-12-21T10:00:00", "%Y-%m-%dT%H:%M:%S").unwrap();
        assert_eq!(import_folder_name(now, "Möte: kund?.mp3"), "inspelning-20261221-100000-Möte-kund");
        assert_eq!(import_folder_name(now, "?.mp3"), "inspelning-20261221-100000");
    }
}
