use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result};
use gtk4::{self as gtk, glib, prelude::*};
use serde::{Deserialize, Serialize};

use crate::{
    gaze::{Output, Prediction},
    language::{Language, tr, tr_format},
};

const MIN_GAIN: f64 = 60.0;
const MAX_GAIN: f64 = 160.0;
const MAX_OFFSET: f64 = 160.0;
const DEFAULT_KEYBOARD_DELAY_MS: u32 = 1500;
const DEFAULT_MOUSE_DELAY_MS: u32 = 450;
const MAX_INPUT_DELAY_MS: u32 = 10_000;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
struct Axis {
    gain: f64,
    offset: f64,
}

impl Default for Axis {
    fn default() -> Self {
        Self {
            gain: 100.0,
            offset: 0.0,
        }
    }
}

impl Axis {
    fn apply(self, value: f64, center: f64) -> f64 {
        let gain = self.gain.clamp(MIN_GAIN, MAX_GAIN) / 100.0;
        let offset = self.offset.clamp(-MAX_OFFSET, MAX_OFFSET);
        center + (value - center) * gain + offset
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default)]
pub struct Sensitivity {
    pub monitors_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<Language>,
    pub keyboard_delay_ms: u32,
    pub mouse_delay_ms: u32,
    vertical: Axis,
    horizontal: BTreeMap<String, Axis>,
}

impl Default for Sensitivity {
    fn default() -> Self {
        Self {
            monitors_only: false,
            language: None,
            keyboard_delay_ms: DEFAULT_KEYBOARD_DELAY_MS,
            mouse_delay_ms: DEFAULT_MOUSE_DELAY_MS,
            vertical: Axis::default(),
            horizontal: BTreeMap::new(),
        }
    }
}

impl Sensitivity {
    pub fn apply<'a>(&self, raw: Prediction<'a>, outputs: &'a [Output]) -> Option<Prediction<'a>> {
        let reference = outputs
            .iter()
            .find(|out| {
                out.name.starts_with("eDP")
                    || out.name.starts_with("LVDS")
                    || out.name.starts_with("DSI")
            })
            .or_else(|| {
                outputs.iter().min_by(|left, right| {
                    left.y
                        .total_cmp(&right.y)
                        .then_with(|| left.x.total_cmp(&right.x))
                })
            })?;
        let top = outputs.iter().map(|out| out.y).reduce(f64::min)?;
        let bottom = outputs
            .iter()
            .map(|out| out.y + out.height)
            .reduce(f64::max)?;
        let (x, raw_y) = raw.point;
        let neutral = reference.point((0.5, 0.5)).1;
        let y = self
            .vertical
            .apply(raw_y, neutral)
            .clamp(top, bottom - 0.001);
        let mut matches = outputs.iter().filter(|output| output.at((x, y)).is_some());
        let output = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(Prediction {
            output: &output.name,
            point: (self.adjust_x(output, x), y),
        })
    }

    fn adjust_x(&self, output: &Output, x: f64) -> f64 {
        self.horizontal
            .get(&output.name)
            .copied()
            .unwrap_or_default()
            .apply(x, output.point((0.5, 0.5)).0)
            .clamp(output.x, output.x + output.width - 0.001)
    }

    pub fn side_gaze<'a>(
        &self,
        (x, y): (f64, f64),
        outputs: &'a [Output],
    ) -> Option<(&'a str, f64)> {
        let lower = outputs.iter().max_by(|a, b| a.y.total_cmp(&b.y))?;
        let stacked = outputs.iter().any(|upper| {
            upper.y + upper.height <= lower.y
                && upper.x < lower.x + lower.width
                && lower.x < upper.x + upper.width
        });
        // Forgive modest downward projection error, while rejecting points far below the screen.
        let y_limit = lower.y + lower.height * 1.30;
        (stacked
            && (lower.x..lower.x + lower.width).contains(&x)
            && (lower.y..y_limit).contains(&y))
        .then(|| (lower.name.as_str(), self.adjust_x(lower, x)))
    }
}

pub fn load(path: &std::path::Path) -> Result<Sensitivity> {
    Ok(crate::load_json(path)
        .context(tr!(
            "Could not read sensitivity settings",
            "Не вдалося прочитати чутливість"
        ))?
        .unwrap_or_default())
}

struct AxisControls {
    gain: gtk::Scale,
    offset: gtk::Scale,
}

impl AxisControls {
    fn read(&self) -> Axis {
        Axis {
            gain: self.gain.value(),
            offset: self.offset.value(),
        }
    }

    fn reset(&self) {
        self.gain.set_value(100.0);
        self.offset.set_value(0.0);
    }
}

fn add_axis(parent: &gtk::Box, name: &str, offset_caption: &str, axis: Axis) -> AxisControls {
    let title = gtk::Label::new(Some(name));
    title.set_xalign(0.0);
    title.add_css_class("heading");
    parent.append(&title);
    let slider =
        |caption: &str, min: f64, max: f64, value: f64, neutral: f64, unit: &'static str| {
            let label = gtk::Label::new(Some(caption));
            label.set_xalign(0.0);
            let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, min, max, 1.0);
            scale.set_draw_value(true);
            scale.set_digits(0);
            scale.set_value(value.clamp(min, max));
            scale.add_mark(neutral, gtk::PositionType::Bottom, None);
            scale.set_format_value_func(move |_, value| format!("{value:.0}{unit}"));
            label.set_mnemonic_widget(Some(&scale));
            parent.append(&label);
            parent.append(&scale);
            scale
        };
    AxisControls {
        gain: slider(
            tr!("Sensitivity", "Чутливість"),
            MIN_GAIN,
            MAX_GAIN,
            axis.gain,
            100.0,
            "%",
        ),
        offset: slider(
            offset_caption,
            -MAX_OFFSET,
            MAX_OFFSET,
            axis.offset,
            0.0,
            tr!(" px", " пкс"),
        ),
    }
}

fn delay_control(parent: &gtk::Box, caption: &str, value: u32) -> gtk::SpinButton {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let label = gtk::Label::new(Some(caption));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_hexpand(true);
    let delay = gtk::SpinButton::with_range(0.0, f64::from(MAX_INPUT_DELAY_MS), 50.0);
    delay.set_numeric(true);
    delay.set_value(f64::from(value.min(MAX_INPUT_DELAY_MS)));
    label.set_mnemonic_widget(Some(&delay));
    row.append(&label);
    row.append(&delay);
    parent.append(&row);
    delay
}

pub fn edit(path: PathBuf, outputs: Vec<Output>) -> Result<()> {
    gtk::init().context(tr!(
        "Could not open sensitivity settings",
        "Не вдалося відкрити налаштування чутливості"
    ))?;
    let settings = load(&path)?;
    let window = gtk::Window::builder()
        .title(tr!(
            "Settings · Wayland Glance",
            "Налаштування · Wayland Glance"
        ))
        .default_width(480)
        .default_height(550)
        .build();
    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let form = gtk::Box::new(gtk::Orientation::Vertical, 8);
    for widget in [&root, &form] {
        widget.set_margin_top(12);
        widget.set_margin_bottom(12);
        widget.set_margin_start(16);
        widget.set_margin_end(16);
    }
    let language_options = [None, Some(Language::En), Some(Language::Uk)];
    let language = gtk::DropDown::from_strings(&[
        tr!("System language", "Мова системи"),
        "English",
        "Українська",
    ]);
    let language_label = gtk::Label::new(Some(tr!("Language", "Мова")));
    language_label.set_xalign(0.0);
    language_label.set_mnemonic_widget(Some(&language));
    let selected = match settings.language {
        None => 0,
        Some(Language::En) => 1,
        Some(Language::Uk) => 2,
    };
    language.set_selected(selected);
    let language_hint = gtk::Label::new(Some(tr!(
        "Restart Wayland Glance after applying a language change.",
        "Застосуй зміну мови й перезапусти Wayland Glance.",
    )));
    language_hint.set_wrap(true);
    language_hint.set_xalign(0.0);
    language_hint.add_css_class("dim-label");
    form.append(&language_label);
    form.append(&language);
    form.append(&language_hint);

    let monitors_only =
        gtk::CheckButton::with_label(tr!("Switch between monitors only", "Тільки між моніторами"));
    monitors_only.set_active(settings.monitors_only);
    form.append(&monitors_only);

    let keyboard_delay = delay_control(
        &form,
        tr!("Resume after typing (ms)", "Відновлення після друку (мс)"),
        settings.keyboard_delay_ms,
    );
    let mouse_delay = delay_control(
        &form,
        tr!(
            "Resume after using the mouse (ms)",
            "Відновлення після роботи з мишею (мс)"
        ),
        settings.mouse_delay_ms,
    );
    let shortcuts = gtk::Button::with_label(tr!("Keyboard shortcuts…", "Комбінації клавіш…"));
    shortcuts.set_halign(gtk::Align::Start);
    form.append(&shortcuts);
    let shortcut_hint = gtk::Label::new(Some(tr!(
        "The button opens KWin in KDE Shortcuts. Search for Wayland Glance to find pause/resume and correction.",
        "Кнопка відкриває розділ KWin у скороченнях KDE. Введи Wayland Glance у пошуку, щоб знайти паузу й позначення промаху."
    )));
    shortcut_hint.set_wrap(true);
    shortcut_hint.set_xalign(0.0);
    shortcut_hint.add_css_class("dim-label");
    form.append(&shortcut_hint);

    let intro = gtk::Label::new(Some(tr!(
        "100% uses the calibrated sensitivity. Adjust the offset if your gaze consistently lands in a neighboring window or on another screen.",
        "100% — як під час калібрування. Зсув допомагає, якщо погляд систематично потрапляє в сусіднє вікно або на сусідній екран."
    )));
    intro.set_wrap(true);
    intro.set_xalign(0.0);
    form.append(&intro);

    let vertical = add_axis(
        &form,
        tr!("All monitors · up / down", "Усі монітори · вгору / вниз"),
        tr!("Offset (− up, + down)", "Зсув (− вгору, + вниз)"),
        settings.vertical,
    );
    let horizontal: Vec<_> = outputs
        .into_iter()
        .map(|output| {
            let axis = settings
                .horizontal
                .get(&output.name)
                .copied()
                .unwrap_or_default();
            let controls = add_axis(
                &form,
                &tr_format!("{} · left / right", "{} · вліво / вправо", output.name),
                tr!("Offset (− left, + right)", "Зсув (− вліво, + вправо)"),
                axis,
            );
            (output.name, controls)
        })
        .collect();
    scroll.set_child(Some(&form));
    root.append(&scroll);

    let error = gtk::Label::new(None);
    error.set_wrap(true);
    error.add_css_class("error");
    root.append(&error);
    shortcuts.connect_clicked({
        let error = error.clone();
        move |_| {
            let launcher = gtk::gio::SubprocessLauncher::new(gtk::gio::SubprocessFlags::NONE);
            match launcher.spawn(&[
                std::ffi::OsStr::new("kcmshell6"),
                std::ffi::OsStr::new("--args"),
                std::ffi::OsStr::new("kwin"),
                std::ffi::OsStr::new("kcm_keys"),
            ]) {
                Ok(_) => error.set_text(""),
                Err(problem) => error.set_text(&tr_format!(
                    "Could not open KDE Shortcuts. {problem}",
                    "Не вдалося відкрити налаштування комбінацій KDE. {problem}"
                )),
            }
        }
    });
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let reset = gtk::Button::with_label(tr!("Reset", "Скинути"));
    let cancel = gtk::Button::with_label(tr!("Cancel", "Скасувати"));
    let save = gtk::Button::with_label(tr!("Apply", "Застосувати"));
    save.add_css_class("suggested-action");
    for button in [&reset, &cancel, &save] {
        actions.append(button);
    }
    root.append(&actions);
    window.set_child(Some(&root));
    window.set_default_widget(Some(&save));
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed({
        let window = window.downgrade();
        move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                if let Some(window) = window.upgrade() {
                    window.close();
                }
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        }
    });
    window.add_controller(keys);

    let loop_ = glib::MainLoop::new(None, false);
    window.connect_close_request({
        let loop_ = loop_.clone();
        move |_| {
            loop_.quit();
            glib::Propagation::Proceed
        }
    });
    cancel.connect_clicked({
        let window = window.downgrade();
        move |_| {
            if let Some(window) = window.upgrade() {
                window.close();
            }
        }
    });
    let controls = std::rc::Rc::new((vertical, horizontal));
    reset.connect_clicked({
        let controls = controls.clone();
        let monitors_only = monitors_only.clone();
        let keyboard_delay = keyboard_delay.clone();
        let mouse_delay = mouse_delay.clone();
        move |_| {
            monitors_only.set_active(false);
            keyboard_delay.set_value(f64::from(DEFAULT_KEYBOARD_DELAY_MS));
            mouse_delay.set_value(f64::from(DEFAULT_MOUSE_DELAY_MS));
            controls.0.reset();
            for (_, axis) in &controls.1 {
                axis.reset();
            }
        }
    });
    let staged = std::cell::RefCell::new(settings);
    save.connect_clicked({
        let window = window.downgrade();
        move |_| {
            let mut settings = staged.borrow_mut();
            settings.monitors_only = monitors_only.is_active();
            keyboard_delay.update();
            mouse_delay.update();
            settings.keyboard_delay_ms = keyboard_delay.value_as_int() as u32;
            settings.mouse_delay_ms = mouse_delay.value_as_int() as u32;
            settings.language = language_options
                .get(language.selected() as usize)
                .copied()
                .flatten();
            settings.vertical = controls.0.read();
            for (name, axis) in &controls.1 {
                settings.horizontal.insert(name.clone(), axis.read());
            }
            match crate::save_json(&path, &*settings) {
                Ok(()) => {
                    if let Some(window) = window.upgrade() {
                        window.close();
                    }
                }
                Err(problem) => error.set_text(&tr_format!(
                    "Could not save settings. {problem:#}",
                    "Не вдалося зберегти налаштування. {problem:#}"
                )),
            }
        }
    });
    window.present();
    loop_.run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_delays_default_for_older_settings_and_round_trip() {
        let mut settings: Sensitivity = serde_json::from_str(r#"{"monitors_only":true}"#).unwrap();
        assert_eq!(settings.keyboard_delay_ms, 1500);
        assert_eq!(settings.mouse_delay_ms, 450);

        settings.keyboard_delay_ms = 0;
        settings.mouse_delay_ms = 1234;
        let reopened: Sensitivity =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(reopened.keyboard_delay_ms, 0);
        assert_eq!(reopened.mouse_delay_ms, 1234);
    }

    #[test]
    fn language_preference_is_optional_and_round_trips() {
        let mut legacy: Sensitivity = serde_json::from_str(r#"{"monitors_only":true}"#).unwrap();
        assert_eq!(legacy.language, None);
        assert!(legacy.monitors_only);

        for language in [Language::En, Language::Uk] {
            legacy.language = Some(language);
            let json = serde_json::to_string(&legacy).unwrap();
            let reopened: Sensitivity = serde_json::from_str(&json).unwrap();
            assert_eq!(reopened.language, Some(language));
            assert!(reopened.monitors_only);
        }
    }

    #[test]
    fn gain_and_offset_apply_on_the_correct_axes_and_monitors() {
        let outputs = vec![
            Output {
                name: "HDMI".into(),
                x: 0.0,
                y: 0.0,
                width: 1000.0,
                height: 1000.0,
            },
            Output {
                name: "eDP-1".into(),
                x: 0.0,
                y: 1000.0,
                width: 1000.0,
                height: 1000.0,
            },
        ];
        let raw = || Prediction {
            output: "eDP-1",
            point: (650.0, 1100.0),
        };
        let mut settings: Sensitivity = serde_json::from_str("{}").unwrap();
        assert_eq!(
            settings.side_gaze((650.0, 2240.0), &outputs),
            Some(("eDP-1", 650.0))
        );
        assert!(settings.side_gaze((650.0, 2310.0), &outputs).is_none());
        assert!(settings.side_gaze((650.0, 900.0), &outputs).is_none());
        let neutral = settings.apply(raw(), &outputs).unwrap();
        assert_eq!((neutral.output, neutral.point), ("eDP-1", (650.0, 1100.0)));
        settings.vertical.gain = 150.0;
        settings.horizontal.insert(
            "HDMI".into(),
            Axis {
                gain: 140.0,
                offset: -20.0,
            },
        );
        let tuned = settings.apply(raw(), &outputs).unwrap();
        assert_eq!((tuned.output, tuned.point), ("HDMI", (690.0, 900.0)));
        let restored: Sensitivity =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        let lower = restored
            .apply(
                Prediction {
                    output: "eDP-1",
                    point: (650.0, 1600.0),
                },
                &outputs,
            )
            .unwrap();
        assert_eq!((lower.output, lower.point), ("eDP-1", (650.0, 1650.0)));
    }
}
