//! Console menus and display geometry. Retain the view while switching VMs or reconnecting.
use super::*;
use crate::commands::{self, Command, Options};
use craft_ui::contract::TooltipSpec;
use craft_ui::menu::{MenuBar, MenuItem, MenuTitle};
use egui::{Rect, Vec2};
use std::borrow::Cow;

#[derive(Default)]
pub(super) struct View {
    actual: bool,
    follow: bool,
    pan: Vec2,
}

#[derive(Clone, Copy)]
pub(super) enum Choice {
    Keys(&'static [u32]),
    Host(Command),
    Fit,
    Actual,
    Follow,
    /// Start or stop recording the guest's network traffic.
    Traffic(bool),
    Center,
    Eject,
    /// Change the floppy disk (true) or eject it.
    Floppy(bool),
    Network(bool),
    /// Set the guest's memory target to this percentage of its configured memory.
    Memory(u32),
    Paste,
    Copy,
    TypeText,
    Monitor(usize),
    /// Turn sending pointer movement instead of positions on or off.
    HoldPointer,
    /// Copy everything the serial terminal holds to the host clipboard.
    CopyTerminal,
}

/// How an item of the console's menus is marked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    None,
    Check(bool),
    Radio(bool),
}

/// One item of the console's menus. The in-window menu bar and, on a Mac, the system menu bar both
/// show these, so an item runs in one exactly when it runs in the other.
#[derive(Clone)]
pub(super) struct Entry {
    /// The item's id in the system menu bar.
    pub id: Cow<'static, str>,
    pub label: &'static str,
    pub choice: Choice,
    pub enabled: bool,
    pub mark: Mark,
}

/// The console's menus, each title with its items.
pub(super) type Menus = Vec<(&'static str, Vec<Entry>)>;

impl Entry {
    fn new(id: impl Into<Cow<'static, str>>, label: &'static str, choice: Choice, enabled: bool) -> Self {
        Self { id: id.into(), label, choice, enabled, mark: Mark::None }
    }

    fn mark(self, mark: Mark) -> Self {
        Self { mark, ..self }
    }
}

#[cfg(target_os = "macos")]
impl craft_ui::contract::MemoProps for Entry {
    // The id says which choice the item makes.
    fn key(&self, key: &mut craft_ui::contract::MemoKey) {
        let mark = match self.mark {
            Mark::None => 0u8,
            Mark::Check(on) => 2 | u8::from(on),
            Mark::Radio(on) => 4 | u8::from(on),
        };
        (&*self.id, self.label, self.enabled, mark).key(key);
    }
}

impl View {
    /// The items of the Console, Keys, View and Devices menus for this console as it is now.
    pub fn entries(&self, options: Options) -> Menus {
        let live = options.active && !options.blocked;
        let console = commands::MENU
            .iter()
            .map(|&cmd| Entry::new(cmd.native_id(), cmd.label(options), Choice::Host(cmd), cmd.enabled(options)));
        let mut keys: Vec<Entry> = CHORDS
            .iter()
            .map(|&(label, chord)| {
                let id = format!("boxcraft.keys.{}", label.to_ascii_lowercase().replace(['+', ' '], "-"));
                Entry::new(id, label, Choice::Keys(chord), live)
            })
            .collect();
        // Key presses, not clipboard sharing: nothing in the guest takes part.
        if options.type_text {
            keys.push(Entry::new("boxcraft.keys.type-clipboard", "Type clipboard text", Choice::TypeText, live));
        }
        let mut view = vec![
            Entry::new("boxcraft.view.fit", "Fit to window", Choice::Fit, true)
                .mark(Mark::Radio(!self.actual && !self.follow)),
            Entry::new("boxcraft.view.actual", "Actual size", Choice::Actual, true).mark(Mark::Radio(self.actual)),
        ];
        // QEMU's display and Apple's framework take a size request. Hyper-V shares this console.
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            view.push(
                Entry::new("boxcraft.view.follow", "Resize guest to window", Choice::Follow, true)
                    .mark(Mark::Radio(self.follow)),
            );
        }
        view.push(Entry::new("boxcraft.view.center", "Center display", Choice::Center, self.actual));
        if options.terminal == Some(true) {
            view.push(Entry::new(
                "boxcraft.view.copy-terminal",
                "Copy serial terminal text",
                Choice::CopyTerminal,
                !options.blocked,
            ));
        }
        // A guest that reads its pointer as a mouse follows movement, not positions. One on a PS/2
        // mouse alone has no choice, and the mark says so.
        if let Some((held, choice)) = options.hold_pointer {
            view.push(
                Entry::new(
                    "boxcraft.view.hold-pointer",
                    "Hold pointer in guest",
                    Choice::HoldPointer,
                    choice && !options.blocked,
                )
                .mark(Mark::Check(held)),
            );
        }
        if let Some(shown) = options.monitor {
            for (head, (id, label)) in
                [("boxcraft.view.monitor-1", "Monitor 1"), ("boxcraft.view.monitor-2", "Monitor 2")]
                    .into_iter()
                    .enumerate()
            {
                view.push(
                    Entry::new(id, label, Choice::Monitor(head), !options.blocked).mark(Mark::Radio(shown == head)),
                );
            }
        }
        let mut menus = vec![("&Console", console.collect()), ("Keys", keys), ("View", view)];
        if options.optical || options.floppy || options.network || options.balloon || options.paste || options.copy {
            let mut devices = Vec::new();
            if options.optical {
                devices.push(Entry::new("boxcraft.devices.eject", "Eject installer ISO", Choice::Eject, live));
            }
            if options.floppy {
                devices.push(Entry::new(
                    "boxcraft.devices.floppy-change",
                    "Change floppy disk…",
                    Choice::Floppy(true),
                    live,
                ));
                devices.push(Entry::new(
                    "boxcraft.devices.floppy-eject",
                    "Eject floppy disk",
                    Choice::Floppy(false),
                    live,
                ));
            }
            if options.network {
                devices.push(Entry::new(
                    "boxcraft.devices.connect-network",
                    "Connect network",
                    Choice::Network(true),
                    live,
                ));
                devices.push(Entry::new(
                    "boxcraft.devices.disconnect-network",
                    "Disconnect network",
                    Choice::Network(false),
                    live,
                ));
            }
            if let Some(recording) = options.traffic {
                let label = if recording { "Stop traffic capture" } else { "Start traffic capture" };
                devices.push(Entry::new(
                    "boxcraft.devices.traffic",
                    label,
                    Choice::Traffic(!recording),
                    !options.blocked,
                ));
            }
            if options.balloon {
                for (label, percent) in [
                    ("Guest memory: all", 100),
                    ("Guest memory: three quarters", 75),
                    ("Guest memory: half", 50),
                    ("Guest memory: a quarter", 25),
                ] {
                    let id = format!("boxcraft.devices.memory-{percent}");
                    devices.push(Entry::new(id, label, Choice::Memory(percent), live));
                }
            }
            if options.paste {
                devices.push(Entry::new(
                    "boxcraft.devices.paste",
                    "Send host clipboard text to guest",
                    Choice::Paste,
                    live,
                ));
            }
            if options.copy {
                let enabled = options.copied && !options.blocked;
                devices.push(Entry::new(
                    "boxcraft.devices.copy",
                    "Copy guest clipboard text to host",
                    Choice::Copy,
                    enabled,
                ));
            }
            menus.push(("Devices", devices));
        }
        menus
    }

    pub fn menus(&self, ui: &mut Ui, options: Options) -> (bool, Option<Choice>) {
        let pick = std::cell::Cell::new(None);
        let menus = self.entries(options);
        let titles = menus
            .iter()
            .map(|(title, items)| {
                let pick = &pick;
                MenuTitle::new(*title, move |ui| {
                    for entry in items {
                        let mut item = MenuItem::new(entry.label).enabled(entry.enabled);
                        item = match entry.mark {
                            Mark::None => item,
                            Mark::Check(on) => item.check(on),
                            Mark::Radio(on) => item.radio_mark(on),
                        };
                        if let Choice::Host(cmd) = entry.choice {
                            if let Some((_, chord)) = cmd.shortcut() {
                                item = item.shortcut(commands::host_keys(chord));
                            }
                            if let Some(reason) = cmd.unavailable(options) {
                                item = item.tooltip(TooltipSpec::new(entry.label).disabled_text(reason));
                            }
                        }
                        if item.show(ui).ran {
                            pick.set(Some(entry.choice));
                        }
                    }
                })
            })
            .collect();
        // Keep Alt and F10 available to firmware and guest applications during capture.
        let menu = MenuBar::new("Console menu", titles).in_view(true).keyboard(!options.captured).show(ui);
        (menu.open || menu.opened, pick.get())
    }

    pub fn set_size(&mut self, actual: bool) {
        *self = Self { actual, ..Default::default() };
    }

    /// Draw fitted, and ask the guest for the size of the console area.
    pub fn set_follow(&mut self) {
        *self = Self { follow: true, ..Default::default() };
    }

    pub fn follow(&self) -> bool {
        self.follow
    }

    pub fn actual(&self) -> bool {
        self.actual
    }

    pub fn rect(&mut self, area: Rect, size: Vec2, density: f32, delta: Vec2) -> Rect {
        if !self.actual {
            let scale = (area.width() / size.x).min(area.height() / size.y);
            return Rect::from_center_size(area.center(), size * scale);
        }
        let native = size / density;
        let limit = ((native - area.size()) * 0.5).max(Vec2::ZERO);
        self.pan = (self.pan + delta).clamp(-limit, limit);
        let display = Rect::from_center_size(area.center() + self.pan, native);
        // Keep the first texel on a physical screen pixel, including at fractional host scale.
        Rect::from_min_size((display.min * density).round() / density, native)
    }

    pub fn pan_delta(&self, ui: &Ui, available: bool) -> Option<Vec2> {
        if !(self.actual && available) {
            return None;
        }
        ui.input(|i| {
            if i.pointer.button_down(egui::PointerButton::Middle) {
                Some(i.pointer.delta())
            } else if i.smooth_scroll_delta != Vec2::ZERO {
                Some(i.smooth_scroll_delta)
            } else {
                None
            }
        })
    }
}

// RFB uses X11 keysyms. Keep modifiers down until the non-modifier has been released.
const CTRL: u32 = 0xffe3;
const ALT: u32 = 0xffe9;
const CHORDS: &[(&str, &[u32])] = &[
    ("Escape", &[0xff1b]),
    ("Print Screen", &[0xff61]),
    ("Super", &[0xffeb]),
    ("Ctrl+Esc", &[CTRL, 0xff1b]),
    ("Alt+Tab", &[ALT, 0xff09]),
    ("Alt+F4", &[ALT, 0xffc1]),
    ("Ctrl+Alt+F1", &[CTRL, ALT, 0xffbe]),
    ("Ctrl+Alt+F2", &[CTRL, ALT, 0xffbf]),
    ("Ctrl+Alt+F3", &[CTRL, ALT, 0xffc0]),
    ("Ctrl+Alt+F4", &[CTRL, ALT, 0xffc1]),
    ("Ctrl+Alt+F5", &[CTRL, ALT, 0xffc2]),
    ("Ctrl+Alt+F6", &[CTRL, ALT, 0xffc3]),
    ("Ctrl+Alt+F7", &[CTRL, ALT, 0xffc4]),
    ("Ctrl+Alt+F8", &[CTRL, ALT, 0xffc5]),
    ("Ctrl+Alt+F9", &[CTRL, ALT, 0xffc6]),
    ("Ctrl+Alt+F10", &[CTRL, ALT, 0xffc7]),
    ("Ctrl+Alt+F11", &[CTRL, ALT, 0xffc8]),
    ("Ctrl+Alt+F12", &[CTRL, ALT, 0xffc9]),
];

pub(super) fn sequence(keys: &[u32]) -> impl Iterator<Item = (u32, bool)> + '_ {
    keys.iter().map(|&k| (k, true)).chain(keys.iter().rev().map(|&k| (k, false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_virtual_terminal_chord_releases_in_reverse() {
        for (i, (_, chord)) in CHORDS[6..].iter().enumerate() {
            let f = 0xffbe + i as u32;
            assert_eq!(
                sequence(chord).collect::<Vec<_>>(),
                [(CTRL, true), (ALT, true), (f, true), (f, false), (ALT, false), (CTRL, false)]
            );
        }
    }

    #[test]
    fn panning_is_limited_at_native_pixels_and_resets_on_fit() {
        let area = Rect::from_min_size(egui::pos2(8., 100.), egui::vec2(800., 400.));
        let size = egui::vec2(1920., 1080.);
        let mut view = View::default();
        view.set_size(true);
        let rect = view.rect(area, size, 2., Vec2::splat(1000.));
        assert_eq!(rect.min, area.min);
        assert_eq!(rect.size(), size * 0.5);
        assert_eq!(view.rect(area, size, 2., Vec2::splat(-1000.)).max, area.max);
        view.set_size(false);
        let fitted = view.rect(area, size, 2., Vec2::ZERO);
        assert_eq!(fitted.center(), area.center());
        assert!(fitted.width() <= area.width());
        assert_eq!(fitted.height(), area.height());
    }
}
