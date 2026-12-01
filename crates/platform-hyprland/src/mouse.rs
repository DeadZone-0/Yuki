use std::process::Command;

use serde::Deserialize;

const MODS: &str = "SUPER SHIFT";
const MOD_MASK: u32 = 65;
const SHORTCUTS: [(&str, &str); 2] = [("mouse:272", "yuki-snowball"), ("mouse:273", "yuki-drop")];

#[derive(Deserialize)]
struct Binding {
    key: String,
    modmask: u32,
    submap: String,
    description: String,
}

impl Binding {
    fn matches(&self, key: &str) -> bool {
        self.key == key && self.modmask == MOD_MASK && self.submap.is_empty()
    }
}

pub(crate) struct MouseBindings(Vec<(&'static str, &'static str)>);

impl MouseBindings {
    pub(crate) fn install() -> Self {
        let mut owned = Self(Vec::new());
        let binds: Vec<Binding> = match crate::windows::query("binds") {
            Ok(binds) => binds,
            Err(error) => {
                tracing::warn!(%error, "could not check mouse shortcuts");
                return owned;
            }
        };
        for (key, event) in SHORTCUTS {
            if let Some(bind) = binds.iter().find(|bind| bind.matches(key)) {
                if bind.description != event {
                    tracing::warn!(key, "Super+Shift mouse shortcut is already in use");
                }
                continue;
            }
            let legacy = format!("{MODS},{key},{event},event,{event}");
            let lua = format!(
                r#"hl.bind("SUPER + SHIFT + {key}", hl.dsp.event("{event}"), {{ description = "{event}" }})"#
            );
            if keyword("bindd", &legacy, &lua) {
                owned.0.push((key, event));
            }
        }
        owned
    }
}

impl Drop for MouseBindings {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let Ok(binds) = crate::windows::query::<Vec<Binding>>("binds") else {
            return;
        };
        for (key, event) in &self.0 {
            let mut matching = binds.iter().filter(|bind| bind.matches(key));
            if matching
                .next()
                .is_some_and(|bind| bind.description == *event)
                && matching.next().is_none()
            {
                keyword(
                    "unbind",
                    &format!("{MODS},{key}"),
                    &format!(r#"hl.unbind("SUPER + SHIFT + {key}")"#),
                );
            }
        }
    }
}

fn keyword(name: &str, legacy: &str, lua: &str) -> bool {
    let run = |args: &[&str]| {
        Command::new("hyprctl")
            .args(args)
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let result = match run(&["keyword", name, legacy]) {
        Ok(message) if message.contains("Use eval.") => run(&["eval", lua]),
        result => result,
    };
    if result.as_ref().is_ok_and(|message| message == "ok") {
        return true;
    }
    tracing::warn!(?result, "could not update snowball mouse shortcut");
    false
}
