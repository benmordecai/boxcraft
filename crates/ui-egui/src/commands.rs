//! Console menus, toolbar and host key combinations use the same availability rules.
use super::*;
use craft_ui::buttons::IconButton;
use craft_ui::contract::TooltipSpec;
use egui::{Event, Key};

#[derive(Clone, Copy, Default)]
pub(super) struct Options {
    pub active: bool,
    pub paused: bool,
    pub captured: bool,
    pub frame: bool,
    pub fullscreen: bool,
    pub blocked: bool,
    /// The guest runs from a disk in a session that outlives this window, so it can be suspended to disk.
    pub suspend: bool,
    pub optical: bool,
    /// The guest has a floppy drive whose disk can be changed.
    pub floppy: bool,
    pub network: bool,
    /// This session has a memory balloon.
    pub balloon: bool,
    /// Whether a traffic capture is recording, for sessions that can record one.
    pub traffic: Option<bool>,
    /// This session may send host clipboard text to the guest.
    pub paste: bool,
    /// This session may copy guest clipboard text, and whether the guest has offered any.
    pub copy: bool,
    pub copied: bool,
    /// This console can type host clipboard text into the guest as key presses.
    pub type_text: bool,
    /// Whether the console holds the pointer and sends movement, and whether that is a choice. Only a
    /// QEMU console says which the guest takes.
    pub hold_pointer: Option<(bool, bool)>,
    /// The guest monitor being shown, counted from 0, when the session has more than one.
    pub monitor: Option<usize>,
    /// Whether the serial terminal shows instead of the display, for a guest whose serial port is a socket.
    pub terminal: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Manager,
    Capture,
    Pause,
    SecureAttention,
    Screenshot,
    FullScreen,
    /// Switch to the other guest monitor. Offered in the toolbar of a session with two.
    Monitor,
    /// Switch between the guest's display and a text terminal on its serial port. Offered for a disk
    /// guest whose serial port is a socket.
    Terminal,
    Shutdown,
    /// Save the guest's memory to its folder and stop it. Offered in the Console menu of a disk guest.
    Suspend,
    Reset,
    PowerOff,
}

use Command::*;
const TOOLBAR: &[Command] =
    &[Pause, SecureAttention, Screenshot, FullScreen, Monitor, Terminal, Shutdown, Reset, PowerOff];
pub(super) const MENU: &[Command] =
    &[Manager, Capture, Pause, SecureAttention, Screenshot, FullScreen, Terminal, Shutdown, Suspend, Reset, PowerOff];

impl Command {
    pub(super) fn label(self, options: Options) -> &'static str {
        match self {
            Manager => "Manager",
            Capture => "Send input to guest",
            Pause if options.paused => "Resume",
            Pause => "Pause",
            SecureAttention => "Ctrl+Alt+Del",
            Screenshot => "Screenshot",
            FullScreen if options.fullscreen => "Window",
            FullScreen => "Full screen",
            Monitor if options.monitor == Some(1) => "Show monitor 1",
            Monitor => "Show monitor 2",
            Terminal if options.terminal == Some(true) => "Show display",
            Terminal => "Serial terminal",
            Shutdown => "Shut down",
            Suspend => "Suspend",
            // These two ask before they act, as the same items of the Machine menu do.
            Reset => "Reset…",
            PowerOff => "Power off…",
        }
    }

    /// Why this command is off, where one sentence says it for certain. Shown on the disabled control.
    pub(super) fn unavailable(self, options: Options) -> Option<&'static str> {
        if self.enabled(options) {
            return None;
        }
        Some(match self {
            _ if options.blocked => "Answer the question above first.",
            Suspend if !options.suspend => "Only a guest that runs from a disk in the background can be suspended.",
            Monitor => "This guest has one monitor.",
            Terminal => "Set the machine's serial port to Socket in Settings, then start it from disk again.",
            Screenshot => "The guest has not drawn anything yet.",
            SecureAttention | Shutdown | Reset | Capture if options.paused => "Resume the guest first.",
            _ => "The guest is still starting.",
        })
    }

    fn icon(self, options: Options) -> &'static str {
        match self {
            Manager => "arrow_left_fixed",
            Capture | SecureAttention => "keyboard",
            Pause if options.paused => "play",
            Pause => "pause",
            Screenshot => "camera",
            FullScreen | Monitor => "monitor",
            Terminal if options.terminal == Some(true) => "monitor",
            Terminal => "code",
            Shutdown => "circle",
            Suspend => "drive",
            Reset => "refresh",
            PowerOff => "square",
        }
    }

    pub(super) fn enabled(self, options: Options) -> bool {
        !options.blocked
            && match self {
                Manager | FullScreen | PowerOff => true,
                Monitor => options.monitor.is_some(),
                Terminal => options.terminal.is_some(),
                Pause => options.active || options.paused,
                // A paused guest is saved as it stands.
                Suspend => options.suspend && (options.active || options.paused),
                Screenshot => options.frame,
                // The serial terminal takes typing whether or not the display has drawn.
                Capture => options.active && (options.frame || options.terminal == Some(true)),
                SecureAttention | Shutdown | Reset => options.active,
            }
    }

    pub(super) fn shortcut(self) -> Option<(Key, &'static str)> {
        match self {
            Manager => Some((Key::M, "Ctrl+M")),
            Capture => Some((Key::G, "Ctrl+G")),
            Pause => Some((Key::P, "Ctrl+P")),
            SecureAttention => Some((Key::Delete, "Ctrl+Del")),
            Screenshot => Some((Key::S, "Ctrl+Shift+S")),
            FullScreen => Some((Key::F11, "F11")),
            Reset => Some((Key::R, "Ctrl+R")),
            // The manager's Ctrl+T resets a guest, so the terminal has no key of its own: F10 reaches it.
            Monitor | Terminal | Shutdown | Suspend | PowerOff => None,
        }
    }

    /// This command's item in the system menu bar on a Mac. The power commands share the ids of the
    /// Machine menu's items, so one id names one action wherever the machine is shown.
    pub(super) fn native_id(self) -> &'static str {
        match self {
            Manager => "boxcraft.console.manager",
            Capture => "boxcraft.console.capture",
            Pause => "boxcraft.pause",
            SecureAttention => "boxcraft.ctrl-alt-del",
            Screenshot => "boxcraft.screenshot",
            FullScreen => "boxcraft.full-screen",
            Monitor => "boxcraft.monitor",
            Terminal => "boxcraft.console.serial-terminal",
            Shutdown => "boxcraft.shutdown",
            Suspend => "boxcraft.suspend",
            Reset => "boxcraft.reset",
            PowerOff => "boxcraft.power-off",
        }
    }

    /// The console's key for this command as the system menu bar shows it: Control, not Command. The
    /// menu hands the key press back to the window, so the console still decides what it does and a
    /// guest that has input gets it.
    #[cfg(target_os = "macos")]
    pub(super) fn chord(self) -> Option<craft_keymap::Chord> {
        let key = craft_keymap::Key::from_egui(self.shortcut()?.0)?;
        let mods =
            craft_keymap::Mods { ctrl: self != FullScreen, shift: self == Screenshot, ..craft_keymap::Mods::NONE };
        Some(craft_keymap::Chord::new(mods, key))
    }

    fn matches(self, event: &Event) -> bool {
        let Some((expected, _)) = self.shortcut() else { return false };
        let Event::Key { key, pressed: true, repeat: false, modifiers, .. } = event else { return false };
        *key == expected
            && !modifiers.alt
            && !modifiers.mac_cmd
            && modifiers.ctrl == (self != FullScreen)
            && modifiers.shift == (self == Screenshot)
    }

    fn button(self, ui: &mut Ui, options: Options, compact: bool) -> bool {
        let label = self.label(options);
        let icon = IconId::new(self.icon(options));
        let variant = if self == PowerOff { Variant::SECONDARY } else { Variant::GHOST };
        let hint = match self.shortcut() {
            Some((_, shortcut)) => format!("{label}   {}", host_keys(shortcut)),
            None => label.to_owned(),
        };
        let hint = match self.unavailable(options) {
            Some(reason) => TooltipSpec::new(hint).disabled_text(reason),
            None => TooltipSpec::new(hint),
        };
        if compact {
            IconButton::new(icon)
                .label(label)
                .tooltip(hint)
                .variant(variant)
                .enabled(self.enabled(options))
                .show(ui)
                .clicked()
        } else {
            Button::new(label)
                .icon(icon)
                .tooltip(hint)
                .variant(variant)
                .enabled(self.enabled(options))
                .show(ui)
                .clicked()
        }
    }

    pub fn manager(ui: &mut Ui, options: Options) -> bool {
        Manager.button(ui, options, ui.available_width() < 565.)
    }
}

fn shortcut(event: &Event, options: Options) -> Option<Command> {
    if options.captured {
        return None;
    }
    MENU.iter().copied().find(|cmd| cmd.enabled(options) && cmd.matches(event))
}

pub(super) fn take_shortcut(ctx: &Context, options: Options) -> Option<Command> {
    ctx.input_mut(|i| {
        if !i.focused {
            return None;
        }
        let (index, command) =
            i.events.iter().enumerate().find_map(|(n, event)| shortcut(event, options).map(|cmd| (n, cmd)))?;
        i.events.remove(index);
        Some(command)
    })
}

pub(super) fn return_to_console(ctx: &Context) -> bool {
    // Not while a menu is open or a text field has the keys, as for the manager's own command keys.
    if craft_ui::menu::bar::is_open(ctx) || ctx.text_edit_focused() {
        return false;
    }
    ctx.input_mut(|i| {
        if i.focused
            && let Some(index) = i.events.iter().position(|event| Manager.matches(event))
        {
            i.events.remove(index);
            return true;
        }
        false
    })
}

pub(super) fn toolbar(ui: &mut Ui, options: Options) -> Option<Command> {
    let width = ui.available_width();
    let mut choice = None;
    ui.horizontal_wrapped(|ui| {
        for &cmd in TOOLBAR {
            if (cmd == Monitor && options.monitor.is_none()) || (cmd == Terminal && options.terminal.is_none()) {
                continue;
            }
            if cmd == Shutdown {
                Divider::vertical().show(ui);
            }
            let compact = width
                < match cmd {
                    SecureAttention => 450.,
                    PowerOff | Pause => 595.,
                    // One more button than a single-monitor toolbar: keep the row from wrapping at the default width.
                    Monitor => 1200.,
                    // The serial terminal keeps its words, which say what it is, and three others give way to it.
                    Reset | FullScreen | Screenshot if options.terminal.is_some() => 1160.,
                    Reset | FullScreen | Screenshot => 960.,
                    _ => 750.,
                };
            if cmd.button(ui, options, compact) {
                choice = Some(cmd);
            }
        }
    });
    choice
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Modifiers;

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, modifiers, physical_key: None, pressed: true, repeat: false }
    }

    #[test]
    fn combinations_are_unique_and_never_steal_captured_input() {
        let ready = Options { active: true, frame: true, ..Default::default() };
        for &cmd in MENU {
            let Some((keycode, _)) = cmd.shortcut() else { continue };
            let modifiers = match cmd {
                FullScreen => Modifiers::NONE,
                Screenshot => Modifiers::CTRL | Modifiers::SHIFT,
                _ => Modifiers::CTRL,
            };
            let event = key(keycode, modifiers);
            assert_eq!(shortcut(&event, ready), Some(cmd));
            for blocked in [Options { captured: true, ..ready }, Options { blocked: true, ..ready }] {
                assert_eq!(shortcut(&event, blocked), None);
            }
            assert_eq!(shortcut(&key(keycode, modifiers | Modifiers::ALT), ready), None);
        }
    }

    /// The system menu hands a key it shows back to the window: the console then runs the same
    /// command, and a guest that has input gets the key instead.
    #[cfg(target_os = "macos")]
    #[test]
    fn system_menu_keys_run_the_console_commands_they_show() {
        let ready = Options { active: true, frame: true, ..Default::default() };
        for &cmd in MENU {
            let Some(chord) = cmd.chord() else {
                assert!(cmd.shortcut().is_none(), "{cmd:?}");
                continue;
            };
            let event = key(chord.key.to_egui(), chord.mods.to_egui(craft_keymap::Platform::Mac));
            assert_eq!(shortcut(&event, ready), Some(cmd));
            assert_eq!(shortcut(&event, Options { captured: true, ..ready }), None);
        }
    }

    #[test]
    fn paused_guest_accepts_only_non_input_commands_and_resume() {
        let paused = Options { paused: true, frame: true, ..Default::default() };
        for &cmd in MENU {
            assert_eq!(cmd.enabled(paused), matches!(cmd, Manager | Pause | Screenshot | FullScreen | PowerOff));
        }
        // Only a disk guest can be suspended to disk, and a paused one is saved as it stands.
        assert!(Suspend.enabled(Options { suspend: true, ..paused }));
        assert!(!Suspend.enabled(Options { active: true, ..Default::default() }));
        // Every command that is off says why, and one that is on gives no reason.
        let live = Options { active: true, frame: true, ..Default::default() };
        for options in [paused, live, Options::default(), Options { blocked: true, ..live }] {
            for &cmd in MENU.iter().chain(TOOLBAR) {
                assert_eq!(cmd.unavailable(options).is_some(), !cmd.enabled(options), "{cmd:?}");
            }
        }
        assert_ne!(Shutdown.unavailable(paused), Suspend.unavailable(live));
        // A command that asks a question first ends in an ellipsis, in the console as in the Machine menu.
        for &cmd in MENU {
            assert_eq!(cmd.label(live).ends_with('…'), matches!(cmd, Reset | PowerOff), "{cmd:?}");
        }
        let mut event = key(Key::P, Modifiers::CTRL);
        if let Event::Key { repeat, .. } = &mut event {
            *repeat = true;
        }
        assert!(shortcut(&event, paused).is_none());
    }
}

/// A console shortcut or hint in the words on this computer's keyboard. The console's own keys are
/// the Control and Option keys on a Mac, which a PC keyboard calls Ctrl and Alt. Names of keys sent
/// to the guest, such as Ctrl+Alt+Del, are the guest's and never pass through here.
pub(super) fn host_keys(pc: &str) -> String {
    host_keys_on(pc, cfg!(target_os = "macos"))
}

fn host_keys_on(pc: &str, mac: bool) -> String {
    if !mac {
        return pc.to_owned();
    }
    // The key egui calls Delete is the forward delete of a Mac keyboard: Fn+Delete on a laptop.
    pc.replace("Ctrl+Del", "Control+Fn+Delete").replace("Ctrl", "Control").replace("Alt", "Option")
}

#[test]
fn console_hints_name_the_keys_of_the_host_keyboard() {
    assert_eq!(host_keys_on("Click or Ctrl+G to send input", true), "Click or Control+G to send input");
    assert_eq!(
        host_keys_on("Guest has input  ·  Ctrl+Alt to release", true),
        "Guest has input  ·  Control+Option to release"
    );
    assert_eq!(host_keys_on("Ctrl+Del", true), "Control+Fn+Delete");
    assert_eq!(host_keys_on("Ctrl+Shift+S", true), "Control+Shift+S");
    for hint in ["Ctrl+Alt to release", "Ctrl+Del", "F11"] {
        assert_eq!(host_keys_on(hint, false), hint);
    }
    // Every console shortcut is shown through this, so none names a key a Mac keyboard lacks.
    for command in [Manager, Capture, Pause, SecureAttention, Screenshot, FullScreen, Reset] {
        let (_, text) = command.shortcut().unwrap();
        let shown = host_keys_on(text, true);
        assert!(!shown.contains("Ctrl") && !shown.contains("Alt"), "{shown}");
    }
}
