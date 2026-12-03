//! Power menu entries: synthetic apps backed by `loginctl` (systemd or
//! elogind).

use crate::apps::App;
use std::env;

/// The power entries in menu order, destructive ones last. Log out is only
/// offered when a known compositor's exit command can be detected.
pub fn entries() -> Vec<App> {
    let mut entries = vec![
        action("Lock", "loginctl lock-session", "system-lock-screen"),
        action("Suspend", "loginctl suspend", "weather-clear-night"),
        action("Hibernate", "loginctl hibernate", "media-playback-pause"),
        action("Reboot", "loginctl reboot", "view-refresh"),
        action("Shut down", "loginctl poweroff", "system-shutdown"),
    ];
    if let Some(logout) = logout_command() {
        entries.insert(1, action("Log out", &logout, "system-log-out"));
    }
    entries
}

/// Ending the session is compositor work: exit Hyprland or sway.
fn logout_command() -> Option<String> {
    if env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        Some("hyprctl dispatch exit".to_owned())
    } else if env::var_os("SWAYSOCK").is_some() {
        Some("swaymsg exit".to_owned())
    } else {
        None
    }
}

fn action(name: &str, exec: &str, icon: &str) -> App {
    App {
        name: name.to_owned(),
        exec: exec.to_owned(),
        terminal: false,
        icon_name: Some(icon.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_launchable_actions() {
        let entries = entries();
        assert!(entries.len() >= 5, "at least the loginctl actions");
        for entry in &entries {
            assert!(!entry.name.is_empty() && !entry.exec.is_empty());
            assert!(
                entry
                    .icon_name
                    .as_deref()
                    .is_some_and(|icon| !icon.is_empty())
            );
            assert!(!entry.terminal);
        }
        let reboot = entries
            .iter()
            .find(|e| e.name == "Reboot")
            .expect("a reboot entry");
        assert_eq!(reboot.exec, "loginctl reboot");
        assert_eq!(
            entries.last().map(|e| e.name.as_str()),
            Some("Shut down"),
            "destructive actions come last"
        );
    }
}
