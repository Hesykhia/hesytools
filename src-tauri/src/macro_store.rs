//! Macros on disk: one pretty-printed JSON file per macro, so they're easy to
//! back up, share, or hand-edit. Files are named after the macro
//! ("Auto rebirth.json"); the id inside the file is what hotkeys, Run macro
//! steps and Screen Watch actions point at, so renaming never breaks those.

use engine::macros::Macro;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct MacroStore {
    dir: PathBuf,
    /// Which file each macro id lives in, so saving doesn't re-read the folder.
    index: Mutex<Option<HashMap<String, PathBuf>>>,
}

impl MacroStore {
    pub fn new(config_dir: &Path) -> Self {
        Self {
            dir: config_dir.join("macros"),
            index: Mutex::new(None),
        }
    }

    /// Every readable macro file with its macro. A file with no usable id
    /// (hand-made or shared) gets a fresh one written into it.
    fn files(&self) -> Vec<(PathBuf, Macro)> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| {
                let text = std::fs::read_to_string(&p).ok()?;
                let mut m: Macro = serde_json::from_str(&text)
                    .map_err(|err| eprintln!("macros: skipping {}: {err}", p.display()))
                    .ok()?;
                // No usable id, or a copy of another file: give it its own.
                if !valid_id(&m.id) || seen.contains(&m.id) {
                    m.id = new_id();
                    let _ = write_atomic(&p, &m);
                }
                seen.insert(m.id.clone());
                Some((p, m))
            })
            .collect()
    }

    /// Newest first. Unreadable files are skipped, not deleted. Files still
    /// named the old way (by id) are renamed after their macro.
    pub fn load_all(&self) -> Vec<Macro> {
        let files = self.files();
        let mut taken: Vec<String> = files.iter().map(|(p, _)| file_key(p)).collect();
        let mut out = Vec::with_capacity(files.len());
        let mut index = HashMap::new();
        for (i, (path, m)) in files.into_iter().enumerate() {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if stem == m.id && file_stem_for(&m.name) != m.id {
                taken[i] = String::new();
                let to = self.free_path(&m.name, &taken);
                let now = if std::fs::rename(&path, &to).is_ok() { to } else { path };
                taken[i] = file_key(&now);
                index.insert(m.id.clone(), now);
            } else {
                index.insert(m.id.clone(), path);
            }
            out.push(m);
        }
        *self.index.lock() = Some(index);
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        out
    }

    /// A path named after `name` that isn't in `taken` (lowercased file
    /// names): "Name.json", then "Name (2).json", ...
    fn free_path(&self, name: &str, taken: &[String]) -> PathBuf {
        let stem = file_stem_for(name);
        (1..)
            .map(|n| if n == 1 { format!("{stem}.json") } else { format!("{stem} ({n}).json") })
            .find(|f| !taken.contains(&f.to_lowercase()))
            .map(|f| self.dir.join(f))
            .expect("some name is free")
    }

    pub fn save(&self, m: &Macro) -> Result<(), String> {
        if !valid_id(&m.id) {
            return Err("That macro has an invalid id".into());
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let mut guard = self.index.lock();
        let index = guard.get_or_insert_with(|| self.files().into_iter().map(|(p, m)| (m.id, p)).collect());
        let old = index.get(&m.id).cloned();
        let taken: Vec<String> = index.iter().filter(|(id, _)| **id != m.id).map(|(_, p)| file_key(p)).collect();
        // Keep the current file if it already fits the name ("Name (2)" stays).
        let path = match &old {
            Some(p) if fits_name(p, &m.name) && !taken.contains(&file_key(p)) => p.clone(),
            _ => self.free_path(&m.name, &taken),
        };
        if let Some(old) = &old
            && old != &path
            && file_key(old) == file_key(&path)
        {
            // Only the letter case changed: rename first, Windows treats them as one file.
            std::fs::rename(old, &path).map_err(|e| e.to_string())?;
        }
        write_atomic(&path, m)?;
        if let Some(old) = old
            && file_key(&old) != file_key(&path)
        {
            let _ = std::fs::remove_file(old);
        }
        index.insert(m.id.clone(), path);
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        if !valid_id(id) {
            return Err("That macro has an invalid id".into());
        }
        let mut guard = self.index.lock();
        let index = guard.get_or_insert_with(|| self.files().into_iter().map(|(p, m)| (m.id, p)).collect());
        if let Some(path) = index.remove(id) {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
                _ => {}
            }
        }
        Ok(())
    }
}

fn write_atomic(path: &Path, m: &Macro) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(m).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Lowercased file name, for comparing the way Windows does.
fn file_key(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Is this file named after `name` (maybe with a " (n)" suffix)?
fn fits_name(p: &Path, name: &str) -> bool {
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let want = file_stem_for(name);
    stem == want
        || stem
            .strip_prefix(&want)
            .and_then(|rest| rest.strip_prefix(" ("))
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n >= 2))
}

/// A macro name made safe as a Windows file name.
pub fn file_stem_for(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            // Times in recording names ("10:07 PM") read best as 10.07.
            ':' => '.',
            c if c.is_control() || r#"<>"/\|?*"#.contains(c) => '_',
            c => c,
        })
        .collect();
    let mut stem: String = cleaned.trim().trim_end_matches(['.', ' ']).chars().take(80).collect();
    stem = stem.trim_end_matches(['.', ' ']).to_string();
    if stem.is_empty() {
        stem = "Untitled macro".into();
    }
    let base = stem.split('.').next().unwrap_or("").trim().to_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&base.as_str())
        || ((base.starts_with("COM") || base.starts_with("LPT")) && base.len() == 4 && base.as_bytes()[3].is_ascii_digit());
    if reserved {
        stem.push('_');
    }
    stem
}

/// Letters, digits, "-" and "_" only (what [`new_id`] makes), so an id is
/// always a plain file name.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Short unique id, safe as a filename.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let ms = now_ms();
    format!(
        "m{ms:x}{:x}",
        COUNTER.fetch_add(1, Ordering::Relaxed) & 0xff
    )
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> (MacroStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("hesy-store-{tag}-{}", new_id()));
        std::fs::create_dir_all(dir.join("macros")).unwrap();
        (MacroStore::new(&dir), dir)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir.join("macros"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn mac(id: &str, name: &str) -> Macro {
        Macro { id: id.into(), name: name.into(), ..Default::default() }
    }

    #[test]
    fn bad_ids_are_refused() {
        let (store, dir) = temp_store("ids");
        for bad in ["", "..", "..\\..\\settings", "../x", "a/b", "C:\\x", "a b", "m.json"] {
            assert!(store.save(&mac(bad, "x")).is_err(), "{bad:?}");
            assert!(store.delete(bad).is_err(), "{bad:?}");
        }
        assert!(valid_id(&new_id()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn files_are_named_after_macros() {
        let (store, dir) = temp_store("names");
        store.save(&mac("a1", "Auto rebirth")).unwrap();
        store.save(&mac("a2", "Auto rebirth")).unwrap();
        store.save(&mac("a3", "what? <yes>")).unwrap();
        assert_eq!(names(&dir), ["Auto rebirth (2).json", "Auto rebirth.json", "what_ _yes_.json"]);
        // Saving again keeps its file; renaming moves it.
        store.save(&mac("a2", "Auto rebirth")).unwrap();
        store.save(&mac("a1", "Fishing")).unwrap();
        assert_eq!(names(&dir), ["Auto rebirth (2).json", "Fishing.json", "what_ _yes_.json"]);
        // Only the case changed.
        store.save(&mac("a1", "fishing")).unwrap();
        assert_eq!(names(&dir), ["Auto rebirth (2).json", "fishing.json", "what_ _yes_.json"]);
        let loaded = store.load_all();
        assert_eq!(loaded.len(), 3);
        store.delete("a2").unwrap();
        assert_eq!(names(&dir), ["fishing.json", "what_ _yes_.json"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn old_id_named_files_are_renamed_on_load() {
        let (store, dir) = temp_store("migrate");
        let m = mac("m1a13f2975ac1", "macro5.0");
        std::fs::write(dir.join("macros").join("m1a13f2975ac1.json"), serde_json::to_string(&m).unwrap()).unwrap();
        let loaded = store.load_all();
        assert_eq!(loaded[0].id, "m1a13f2975ac1");
        assert_eq!(names(&dir), ["macro5.0.json"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn awkward_names() {
        assert_eq!(file_stem_for("  "), "Untitled macro");
        assert_eq!(file_stem_for("con"), "con_");
        assert_eq!(file_stem_for("COM1.txt"), "COM1.txt_");
        assert_eq!(file_stem_for("dots..."), "dots");
        assert_eq!(file_stem_for("a/b\\c"), "a_b_c");
        assert_eq!(file_stem_for("Recording 10:07 PM"), "Recording 10.07 PM");
    }
}
