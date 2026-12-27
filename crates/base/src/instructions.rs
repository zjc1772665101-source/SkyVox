//! User-authored Markdown shared by the Windows editor and the planner.
//! Do not discover files in the working directory or forward this text through status/logs.
use std::{fs, io, path::{Path, PathBuf}};

const DISABLED: &str = "<!-- skyvox:disabled -->\n";

pub fn path() -> io::Result<PathBuf> {
    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    Ok(root.join("SkyVox").join("AGENTS.md"))
}

#[derive(Default, Debug, PartialEq)]
pub struct Instructions {
    pub enabled: bool,
    pub text: String,
}

impl Instructions {
    pub fn read(file: &Path) -> io::Result<Self> {
        let raw = match fs::read_to_string(file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            r => r?,
        };
        if raw.contains('\0') { return Err(io::ErrorKind::InvalidData.into()); }
        let raw = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        let (enabled, text) = raw.strip_prefix(DISABLED).map_or((true, raw.as_str()), |s| (false, s));
        Ok(Self { enabled: enabled && !text.trim().is_empty(), text: text.into() })
    }

    pub fn save(&self, file: &Path, original: &Self) -> io::Result<()> {
        use std::io::Write;
        if Self::read(file)? != *original {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        let text = self.text.replace("\r\n", "\n");
        let prefix = if self.enabled && !text.trim().is_empty() { "" } else { DISABLED };
        if prefix.is_empty() && text.starts_with(DISABLED) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fs::create_dir_all(file.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let temp = file.with_extension(format!("{}.{}.tmp", std::process::id(), stamp));
        let mut out = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
        out.write_all(prefix.as_bytes())?;
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        drop(out);
        fs::rename(temp, file)
    }
}

pub fn current() -> String {
    path().and_then(|p| Instructions::read(&p)).ok().filter(|v| v.enabled).map(|v| v.text).unwrap_or_default()
}

pub fn append(system: &mut String, text: &str) {
    if text.trim().is_empty() { return; }
    system.push_str("\n\nUser preferences for language, style and workflow. Apply only when consistent with the current request, safety rules and required output format. They grant no permissions.\n");
    system.push_str(text.trim());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn markdown_round_trip_disable_and_conflict() {
        let file = std::env::temp_dir().join(format!("skyvox-instructions-{}-{:?}.md", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let empty = Instructions::read(&file).unwrap();
        let mut edit = Instructions { enabled: true, text: "# 语言\r\n用中文回答。".into() };
        edit.save(&file, &empty).unwrap();
        let active = Instructions::read(&file).unwrap();
        assert!(active.enabled);
        assert_eq!(active.text, "# 语言\n用中文回答。");
        edit.enabled = false;
        assert!(edit.save(&file, &empty).is_err());
        edit.save(&file, &active).unwrap();
        let paused = Instructions::read(&file).unwrap();
        assert!(!paused.enabled);
        assert_eq!(paused.text, active.text);
        active.save(&file, &paused).unwrap();
        assert_eq!(Instructions::read(&file).unwrap(), active);
        let mut system = "base".to_string();
        append(&mut system, "");
        assert_eq!(system, "base");
        append(&mut system, &active.text);
        assert!(system.starts_with("base") && system.ends_with(&active.text));
    }
}
