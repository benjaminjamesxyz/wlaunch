//! Freedesktop `.desktop` application discovery, filtering, and launching.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct App {
    pub name: String,
    pub exec: String,
    pub terminal: bool,
    pub icon_name: Option<String>,
}

/// Scan the XDG application directories. The first entry per desktop file ID
/// wins, matching XDG precedence (user dir first, then `$XDG_DATA_DIRS`).
pub fn scan() -> Vec<App> {
    scan_dirs(&data_dirs())
}

pub fn scan_dirs(dirs: &[PathBuf]) -> Vec<App> {
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for dir in dirs {
        walk(dir, "", &mut |path, id| {
            if seen.insert(id.to_owned())
                && let Some(app) = parse(path)
            {
                apps.push(app);
            }
        });
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let data_home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(d) = data_home {
        dirs.push(d.join("applications"));
    }
    let data_dirs =
        env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(env::split_paths(&data_dirs).map(|d| d.join("applications")));
    dirs
}

fn walk(dir: &Path, rel: &str, f: &mut impl FnMut(&Path, &str)) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let id = if rel.is_empty() {
            name.to_owned()
        } else {
            format!("{rel}-{name}")
        };
        let path = entry.path();
        if path.is_dir() {
            walk(&path, &id, f);
        } else if name.ends_with(".desktop") {
            f(&path, &id);
        }
    }
}

fn parse(path: &Path) -> Option<App> {
    let text = fs::read_to_string(path).ok()?;
    let mut in_main = false;
    let mut name = None;
    let mut exec = None;
    let mut is_app = false;
    let mut skip = false;
    let mut terminal = false;
    let mut icon = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Type" => is_app = value == "Application",
            "Name" => {
                name.get_or_insert(value);
            }
            "Exec" => {
                exec.get_or_insert(value);
            }
            "NoDisplay" | "Hidden" => skip |= value == "true",
            "Terminal" => terminal = value == "true",
            "Icon" => {
                icon.get_or_insert(value);
            }
            _ => {}
        }
    }
    if !is_app || skip {
        return None;
    }
    let name = name?;
    let exec = exec?;
    Some(App {
        name: name.to_owned(),
        exec: strip_field_codes(exec),
        terminal,
        icon_name: icon.filter(|i| !i.is_empty()).map(str::to_owned),
    })
}

/// Drop `%f/%F/%u/%U/...` field codes: we pass no arguments.
/// shortcut: `%` inside quoted arguments and `%%` escapes are not handled;
/// rare in shipped .desktop files.
fn strip_field_codes(exec: &str) -> String {
    exec.split_whitespace()
        .filter(|token| !token.starts_with('%'))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Case-insensitive substring filter; prefix matches sort first.
pub fn filter(apps: &[App], query: &str) -> Vec<usize> {
    let q = query.to_lowercase();
    let mut hits: Vec<usize> = apps
        .iter()
        .enumerate()
        .filter(|(_, a)| a.name.to_lowercase().contains(&q))
        .map(|(i, _)| i)
        .collect();
    hits.sort_by_key(|&i| {
        let n = apps[i].name.to_lowercase();
        (!n.starts_with(&q), n)
    });
    hits
}

/// Spawn the command detached; the launcher exits right after, so the child is
/// reparented to init.
pub fn launch(app: &App) -> std::io::Result<()> {
    let cmd = match (app.terminal, env::var("TERMINAL")) {
        (true, Ok(term)) => format!("{term} -e sh -c {}", sh_quote(&app.exec)),
        _ => app.exec.clone(),
    };
    Command::new("sh").arg("-c").arg(cmd).spawn()?;
    Ok(())
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[test]
    fn scan_parse_filter_dedupe() {
        let root = std::env::temp_dir().join(format!("wlaunch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let user = root.join("user/applications");
        let system = root.join("system/applications");
        write(
            &user.join("firefox.desktop"),
            "[Desktop Entry]\nType=Application\nName=Firefox Web Browser\nExec=firefox %u\n",
        );
        write(
            &user.join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Secret\nExec=secret\nNoDisplay=true\n",
        );
        write(
            &user.join("kde/konsole.desktop"),
            "[Desktop Entry]\nType=Application\nName=Konsole\nExec=konsole\nTerminal=true\n",
        );
        // Same desktop ID in a lower-precedence dir must be ignored.
        write(
            &system.join("firefox.desktop"),
            "[Desktop Entry]\nType=Application\nName=Other Firefox\nExec=wrong\n",
        );
        // Not an application / no Exec: skipped.
        write(
            &system.join("link.desktop"),
            "[Desktop Entry]\nType=Link\nName=Just a link\n",
        );

        let apps = scan_dirs(&[user, system]);
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Firefox Web Browser", "Konsole"]);

        let hits = filter(&apps, "fire");
        assert_eq!(hits, [0]);
        assert_eq!(filter(&apps, "FIREFOX").len(), 1);
        assert_eq!(filter(&apps, "zzz"), Vec::new());

        assert_eq!(apps[0].exec, "firefox"); // %u stripped
        assert!(apps[1].terminal);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn field_codes_and_quoting() {
        assert_eq!(strip_field_codes("code %F --flag %u"), "code --flag");
        assert_eq!(strip_field_codes("plain"), "plain");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
    }
}
