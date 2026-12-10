//! Writes the permissions of the plugin's commands.

/// The plugin's commands.
const COMMANDS: &[&str] = &["open", "send", "close"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).build();
}
