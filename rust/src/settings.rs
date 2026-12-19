//! This PC's name as others see it, kept in the same file as the Python version, so an update keeps it.
//! Windows: %APPDATA%\PixShare\settings.json. Mac: ~/Library/Application Support/PixShare/settings.json.

use std::path::PathBuf;

pub fn file() -> Option<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        PathBuf::from(std::env::var_os("HOME")?)
            .join("Library")
            .join("Application Support")
    } else {
        PathBuf::from(std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME"))?)
    };
    Some(base.join("PixShare").join("settings.json"))
}

pub fn load_name() -> String {
    let saved = file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(clean_name));
    match saved {
        Some(name) if !name.is_empty() => name,
        _ => default_name(),
    }
}

pub fn save_name(name: &str) -> std::io::Result<()> {
    let f = file().ok_or_else(|| std::io::Error::other("no settings folder"))?;
    std::fs::create_dir_all(f.parent().expect("has a parent"))?;
    std::fs::write(f, serde_json::json!({ "name": name }).to_string())
}

/// The computer's name, the way Python's str.title() writes it ("DESKTOP-AB1" -> "Desktop-Ab1").
pub fn default_name() -> String {
    match std::env::var("COMPUTERNAME") {
        Ok(n) if !n.trim().is_empty() => title(&clean_name(&n)),
        _ => "My PC".into(),
    }
}

fn title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = true;
    for c in s.chars() {
        if c.is_alphabetic() {
            if start {
                out.extend(c.to_uppercase());
            } else {
                out.extend(c.to_lowercase());
            }
            start = false;
        } else {
            out.push(c);
            start = true;
        }
    }
    out
}

/// Names come from the network: one short line only (same rule as the Python version).
pub fn clean_name(value: &str) -> String {
    let joined = value.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(40).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_one_short_line() {
        assert_eq!(clean_name("  Nimal \n\t Perera "), "Nimal Perera");
        assert_eq!(clean_name(""), "");
        assert_eq!(clean_name(&"x".repeat(100)).chars().count(), 40);
        assert_eq!(clean_name("a\u{202e}b").chars().count(), 3); // kept, but always shown as text, never as HTML
    }

    #[test]
    fn computer_names_read_like_python_title() {
        assert_eq!(title("DESKTOP-AB1CD"), "Desktop-Ab1Cd");
        assert_eq!(title("design pc"), "Design Pc");
    }
}
