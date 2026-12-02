mod calibrate;
mod camera;
mod desktop;
mod focus_trace;
mod gaze;
mod gaze_correction;
mod language;
mod sensitivity;

use std::{
    env, fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::mpsc::{self, Sender},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use ksni::{MenuItem, blocking::TrayMethods, menu::StandardItem};
use serde::{Serialize, de::DeserializeOwned};
use zbus::blocking::Connection;

use crate::{
    camera::Camera,
    desktop::Desktop,
    gaze::{Calibration, Output},
    language::{tr, tr_format},
};

#[derive(Clone, Copy)]
enum Action {
    Toggle,
    BeginCorrection,
    CorrectionTarget(u32, f64, f64),
    Calibrate,
    Sensitivity,
    FocusTrace,
    VerticalTest,
    Quit,
}

enum Dialog {
    Calibration,
    Sensitivity { resume: bool },
    VerticalTest { resume: bool },
}

struct Tray {
    actions: Sender<Action>,
    status: String,
    tracking: bool,
    dialog_open: bool,
    trace_open: bool,
    trace_result: Option<String>,
    diagnostics: bool,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "wayland-glance".into()
    }

    fn title(&self) -> String {
        format!("Wayland Glance · {}", self.status)
    }

    fn icon_name(&self) -> String {
        if self.tracking {
            "camera-web"
        } else {
            "media-playback-pause"
        }
        .into()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.actions.send(Action::Toggle);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, action, enabled| {
            StandardItem {
                label: label.into(),
                enabled,
                activate: Box::new(move |tray: &mut Self| {
                    let _ = tray.actions.send(action);
                }),
                ..Default::default()
            }
            .into()
        };
        let status = |label: &str| {
            StandardItem {
                label: label.into(),
                enabled: false,
                ..Default::default()
            }
            .into()
        };
        let mut menu = Vec::new();
        if ![
            tr!("Tracking active", "Стеження активне"),
            tr!("Paused · camera released", "Пауза · камеру звільнено"),
            tr!("Pause", "Пауза"),
        ]
        .contains(&self.status.as_str())
        {
            menu.push(status(&self.status));
        }
        menu.extend([
            item(
                if self.tracking {
                    tr!("Pause", "Пауза")
                } else {
                    tr!("Resume", "Увімкнути")
                },
                Action::Toggle,
                !self.dialog_open,
            ),
            item(
                tr!("Calibrate…", "Калібрувати…"),
                Action::Calibrate,
                !self.dialog_open && !self.trace_open,
            ),
            item(
                tr!("Settings…", "Налаштування…"),
                Action::Sensitivity,
                !self.dialog_open && !self.trace_open,
            ),
        ]);
        if self.diagnostics {
            let available = self.tracking && !self.dialog_open && !self.trace_open;
            menu.extend([
                item(
                    tr!("Focus diagnostics · 15 s", "Діагностика фокуса · 15 с"),
                    Action::FocusTrace,
                    available,
                ),
                item(
                    tr!("Vertical test…", "Тест вертикалі…"),
                    Action::VerticalTest,
                    available,
                ),
            ]);
            if let Some(result) = &self.trace_result {
                menu.push(status(result));
            }
        }
        menu.push(item(tr!("Quit", "Вийти"), Action::Quit, true));
        menu
    }
}

fn config_path() -> Result<PathBuf> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .context(tr!(
            "Could not locate the configuration directory",
            "Не вдалося знайти каталог налаштувань"
        ))?;
    Ok(config.join("wayland-glance/calibration.json"))
}

fn load_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn load_calibration(path: &Path) -> Result<Option<Calibration>> {
    load_json(path).context(tr!(
        "Could not read calibration",
        "Не вдалося прочитати калібрування"
    ))
}

fn load_corrections(
    path: &Path,
    model: Option<&Calibration>,
    device: &str,
    outputs: &[Output],
) -> gaze_correction::Corrections {
    gaze_correction::Corrections::load(path, model, device, outputs).unwrap_or_else(|error| {
        eprintln!("{error:#}");
        Default::default()
    })
}

fn save_calibration(path: &Path, model: &Calibration) -> Result<()> {
    save_json(path, model)
}

fn save_json(path: &Path, value: &impl Serialize) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let parent = path.parent().context(tr!(
        "Missing configuration directory",
        "Немає каталогу налаштувань"
    ))?;
    fs::create_dir_all(parent)?;
    let mut temporary_name = path
        .file_name()
        .context(tr!("Missing file name", "Немає назви файлу"))?
        .to_os_string();
    temporary_name.push(format!(".{}.tmp", std::process::id()));
    let temporary = parent.join(temporary_name);
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temporary)?;
    let save = (|| -> Result<()> {
        serde_json::to_writer(&mut file, value)?;
        file.flush()?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if save.is_err() {
        let _ = fs::remove_file(temporary);
    }
    save
}

fn open_camera(device: &str, model: Option<&Calibration>, outputs: &[Output]) -> Result<Camera> {
    ensure!(
        model.is_some_and(|model| model.matches(device, outputs)),
        tr!("Calibration required", "Потрібне калібрування")
    );
    Camera::open(device)
}

fn start_dialog(device: &str, dialog: &Dialog) -> Result<Child> {
    let mode = match dialog {
        Dialog::Calibration => "--calibrate",
        Dialog::Sensitivity { .. } => "--sensitivity",
        Dialog::VerticalTest { .. } => "--vertical-test",
    };
    Ok(Command::new(env::current_exe()?)
        .args(["--camera", device, mode])
        .env(language::OVERRIDE_ENV, language::current().code())
        .spawn()?)
}

fn set_status(
    handle: &ksni::blocking::Handle<Tray>,
    status: &str,
    tracking: bool,
    dialog_open: bool,
    trace_open: bool,
) {
    handle.update(|tray| {
        tray.status = status.into();
        tray.tracking = tracking;
        tray.dialog_open = dialog_open;
        tray.trace_open = trace_open;
    });
}

fn run(device: &str, diagnostics: bool) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let bus = desktop::session(tx.clone())?;
    let desktop = Desktop::new(&bus)?;
    let mut signature = desktop.load(&bus)?;
    let mut outputs = gaze::layout(&signature)?;
    let path = config_path()?;
    let settings_path = path.with_file_name("sensitivity.json");
    let mut sensitivity = sensitivity::load(&settings_path).unwrap_or_else(|error| {
        eprintln!("{error:#}");
        Default::default()
    });
    desktop.set_input_delays(sensitivity.keyboard_delay_ms, sensitivity.mouse_delay_ms)?;
    let mut model = load_calibration(&path).unwrap_or_else(|error| {
        eprintln!("{error:#}");
        None
    });
    let mut learned = load_corrections(&path, model.as_ref(), device, &outputs);
    let tray = Tray {
        actions: tx,
        status: tr!("Pause", "Пауза").into(),
        tracking: false,
        dialog_open: false,
        trace_open: false,
        trace_result: None,
        diagnostics,
    }
    .spawn()?;
    let mut active = None;
    let mut child = None;
    let mut had_gaze = false;
    let mut trace: Option<focus_trace::FocusTrace> = None;
    let mut last_sample = None;
    let mut correction_serial = 0_u32;
    let mut correction: Option<focus_trace::Correction> = None;
    let mut checked = Instant::now();
    let mut previous_status = String::new();
    let mut status = match open_camera(device, model.as_ref(), &outputs) {
        Ok(camera) => {
            active = Some(camera);
            tr!("Tracking active", "Стеження активне").into()
        }
        Err(error) => format!("{error:#}"),
    };

    loop {
        if let Some((process, dialog)) = &mut child {
            let process: &mut Child = process;
            if let Some(exit) = process.try_wait()? {
                let resume = match dialog {
                    Dialog::Calibration if exit.success() => {
                        model = load_calibration(&path)?;
                        learned = load_corrections(&path, model.as_ref(), device, &outputs);
                        true
                    }
                    Dialog::Calibration => {
                        status = tr!(
                            "Calibration incomplete · paused",
                            "Калібрування не завершено · пауза"
                        )
                        .into();
                        false
                    }
                    Dialog::VerticalTest { resume } => {
                        if exit.success() {
                            tray.update(|tray| {
                                tray.trace_result = Some(
                                    tr!("Vertical test saved", "Тест вертикалі збережено").into(),
                                )
                            });
                        }
                        status = tr!("Paused · camera released", "Пауза · камеру звільнено").into();
                        *resume
                    }
                    Dialog::Sensitivity { resume } => {
                        match sensitivity::load(&settings_path) {
                            Ok(settings) => {
                                if let Err(error) = desktop.set_input_delays(
                                    settings.keyboard_delay_ms,
                                    settings.mouse_delay_ms,
                                ) {
                                    eprintln!("{error:#}");
                                }
                                sensitivity = settings;
                            }
                            Err(error) => eprintln!("{error:#}"),
                        }
                        status = tr!("Paused · camera released", "Пауза · камеру звільнено").into();
                        *resume
                    }
                };
                child = None;
                if resume {
                    match open_camera(device, model.as_ref(), &outputs) {
                        Ok(camera) => {
                            active = Some(camera);
                            status = tr!("Tracking active", "Стеження активне").into();
                        }
                        Err(error) => status = format!("{error:#}"),
                    }
                }
            }
        }
        if let Some(recorder) = &trace
            && (recorder.expired() || active.is_none())
        {
            let reason = if recorder.expired() {
                "completed"
            } else {
                "tracking_stopped"
            };
            finish_trace(&tray, &mut trace, reason);
        }
        if active.is_none() {
            if correction.take().is_some() {
                desktop.cancel_correction(correction_serial);
            }
            last_sample = None;
        } else if correction
            .as_ref()
            .is_some_and(focus_trace::Correction::expired)
        {
            correction = None;
            focus_trace::notify(tr!(
                "Correction timed out",
                "Час для позначення промаху минув"
            ));
        }
        let displayed_status = if correction.is_some() {
            tr!("Click where you were looking", "Клікни там, куди дивився")
        } else if trace.is_some() {
            tr!("Recording focus diagnostics", "Діагностика фокуса · запис")
        } else {
            &status
        };
        if displayed_status != previous_status {
            set_status(
                &tray,
                displayed_status,
                active.is_some(),
                child.is_some(),
                trace.is_some(),
            );
            previous_status = displayed_status.into();
        }

        match rx.recv_timeout(Duration::from_millis(if active.is_some() {
            15
        } else {
            100
        })) {
            Ok(Action::BeginCorrection) if correction.is_none() => {
                if active.is_none() {
                    focus_trace::notify(tr!(
                        "Resume tracking to mark a missed switch",
                        "Увімкни стеження, щоб позначити промах",
                    ));
                    continue;
                }
                correction_serial = correction_serial.wrapping_add(1);
                match desktop.arm_correction(correction_serial) {
                    Ok(Some(reason)) => {
                        correction =
                            Some(focus_trace::Correction::start(last_sample.take(), reason));
                        if had_gaze {
                            let _ =
                                desktop.observe(None, None, sensitivity.monitors_only, &signature);
                            had_gaze = false;
                        }
                        focus_trace::notify(tr!(
                            "Click where you were looking within 10 seconds",
                            "Клікни там, куди дивився, протягом 10 секунд",
                        ));
                    }
                    Ok(None) => focus_trace::notify(tr!(
                        "Could not start correction. Release the mouse buttons and try again.",
                        "Не вдалося почати виправлення. Відпусти кнопки миші й спробуй ще раз.",
                    )),
                    Err(error) => focus_trace::notify(&tr_format!(
                        "Could not start correction. {error:#}",
                        "Не вдалося почати виправлення. {error:#}"
                    )),
                }
            }
            Ok(Action::CorrectionTarget(serial, x, y)) if serial == correction_serial => {
                if let Some(pending) = correction.take() {
                    let example = pending.example();
                    let saved = desktop.layout().and_then(|layout| {
                        ensure!(
                            layout == signature,
                            tr!(
                                "The monitor layout changed",
                                "Розкладка моніторів змінилася"
                            ),
                        );
                        pending.save((x, y), &outputs)
                    });
                    match saved {
                        Ok(report) => {
                            learned = load_corrections(&path, model.as_ref(), device, &outputs);
                            let destination = example
                                .and_then(|(pose, adjusted)| {
                                    learned.apply(
                                        model.as_ref()?,
                                        &pose,
                                        adjusted.and_then(|point| gaze::locate(&outputs, point)),
                                        &outputs,
                                    )
                                })
                                .filter(|prediction| {
                                    gaze::locate(&outputs, (x, y))
                                        .is_some_and(|clicked| clicked.output == prediction.output)
                                });
                            let label = if destination.is_some() {
                                tr!(
                                    "Correction active for similar gaze",
                                    "Корекція активна для схожого погляду",
                                )
                            } else {
                                tr!("Correction example saved", "Приклад промаху збережено")
                            };
                            focus_trace::notify(&format!("{label}\n{}", report.display()));
                        }
                        Err(error) => focus_trace::notify(&tr_format!(
                            "Could not save correction. {error:#}",
                            "Не вдалося зберегти промах. {error:#}",
                        )),
                    }
                }
            }
            Ok(Action::FocusTrace) if active.is_some() && child.is_none() && trace.is_none() => {
                match focus_trace::FocusTrace::start(&signature) {
                    Ok(recorder) => trace = Some(recorder),
                    Err(error) => focus_trace::notify(&tr_format!(
                        "Could not start diagnostics. {error:#}",
                        "Не вдалося почати діагностику. {error:#}"
                    )),
                }
            }
            Ok(Action::Quit) => {
                if correction.take().is_some() {
                    desktop.cancel_correction(correction_serial);
                }
                finish_trace(&tray, &mut trace, "app_exited");
                if let Some((mut process, _)) = child.take() {
                    let _ = process.kill();
                    let _ = process.wait();
                }
                break;
            }
            Ok(Action::Toggle) if child.is_none() => {
                if had_gaze {
                    let _ = desktop.observe(None, None, sensitivity.monitors_only, &signature);
                    had_gaze = false;
                }
                if active.take().is_some() {
                    status = tr!("Paused · camera released", "Пауза · камеру звільнено").into();
                } else {
                    match desktop
                        .layout()
                        .and_then(|new| Ok((gaze::layout(&new)?, new)))
                    {
                        Ok((new_outputs, new)) => {
                            signature = new;
                            outputs = new_outputs;
                            learned = load_corrections(&path, model.as_ref(), device, &outputs);
                            match open_camera(device, model.as_ref(), &outputs) {
                                Ok(camera) => {
                                    active = Some(camera);
                                    status = tr!("Tracking active", "Стеження активне").into();
                                }
                                Err(error) => status = format!("{error:#}"),
                            }
                        }
                        Err(error) => status = format!("{error:#}"),
                    }
                }
            }
            Ok(action @ (Action::Calibrate | Action::Sensitivity | Action::VerticalTest))
                if child.is_none() && trace.is_none() =>
            {
                let dialog = match action {
                    Action::Calibrate => Dialog::Calibration,
                    Action::VerticalTest => Dialog::VerticalTest {
                        resume: active.is_some(),
                    },
                    _ => Dialog::Sensitivity {
                        resume: active.is_some(),
                    },
                };
                let was_tracking = active.take().is_some();
                match start_dialog(device, &dialog) {
                    Ok(process) => {
                        status = match dialog {
                            Dialog::Calibration => tr!("Calibration", "Калібрування"),
                            Dialog::Sensitivity { .. } => {
                                tr!("Sensitivity settings", "Налаштування чутливості")
                            }
                            Dialog::VerticalTest { .. } => tr!("Vertical test", "Тест вертикалі"),
                        }
                        .into();
                        if had_gaze {
                            let _ =
                                desktop.observe(None, None, sensitivity.monitors_only, &signature);
                            had_gaze = false;
                        }
                        child = Some((process, dialog));
                    }
                    Err(error) => {
                        eprintln!("{error:#}");
                        if was_tracking {
                            active = open_camera(device, model.as_ref(), &outputs).ok();
                        }
                        if active.is_none() {
                            status = format!("{error:#}");
                        }
                    }
                }
            }
            _ => {}
        }

        let Some(camera) = &mut active else { continue };
        if checked.elapsed() >= Duration::from_secs(1) {
            checked = Instant::now();
            match desktop.layout() {
                Ok(current) if current == signature => {}
                Ok(_) => {
                    active = None;
                    status = tr!(
                        "Monitor layout changed · check calibration",
                        "Розкладка екранів змінилася · перевір калібрування"
                    )
                    .into();
                    continue;
                }
                Err(error) => {
                    active = None;
                    status = format!("{error:#}");
                    continue;
                }
            }
        }
        let frame = match camera.read() {
            Ok(frame) => frame,
            Err(error) => {
                active = None;
                status = format!("{error:#}");
                continue;
            }
        };
        if correction.is_some() {
            continue;
        }
        let captured = Instant::now();
        let raw = frame
            .as_ref()
            .and_then(|frame| model.as_ref()?.predict(frame));
        let projected = raw
            .map(|gaze| gaze.point)
            .or_else(|| model.as_ref()?.estimate(frame.as_ref()?));
        let baseline = raw.and_then(|raw| sensitivity.apply(raw, &outputs));
        let correction = frame
            .as_ref()
            .and_then(|pose| learned.apply(model.as_ref()?, pose, baseline, &outputs));
        let prediction = correction.or(baseline);
        let monitors_only = sensitivity.monitors_only || correction.is_some();
        let side = if monitors_only {
            None
        } else {
            projected.and_then(|point| sensitivity.side_gaze(point, &outputs))
        };
        let outcome = if let Some(recorder) = &mut trace {
            match desktop.trace_observation(prediction.as_ref(), side, monitors_only, &signature) {
                Ok(response) => {
                    if let Err(error) =
                        recorder.sample(frame.is_some(), projected, raw, prediction, &response)
                    {
                        trace = None;
                        tray.update(|tray| {
                            tray.trace_result = Some(
                                tr!("Diagnostics recording failed", "Помилка запису діагностики")
                                    .into(),
                            )
                        });
                        focus_trace::notify(&tr_format!(
                            "Could not record diagnostics. {error:#}",
                            "Не вдалося записати діагностику. {error:#}"
                        ));
                    }
                    Some(Ok(response["result"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()))
                }
                Err(error) => {
                    finish_trace(&tray, &mut trace, "kwin_error");
                    focus_trace::notify(&format!("{error:#}"));
                    None
                }
            }
        } else if prediction.is_some() || side.is_some() || had_gaze {
            Some(desktop.observe(prediction.as_ref(), side, monitors_only, &signature))
        } else {
            None
        };
        had_gaze = prediction.is_some() || side.is_some();
        last_sample = Some(focus_trace::CorrectionSample {
            captured,
            observation: frame,
            projected,
            adjusted: baseline.map(|prediction| prediction.point),
            effective: prediction.map(|prediction| prediction.point),
            corrected: correction.is_some(),
        });
        if let Some(outcome) = outcome {
            match outcome {
                Ok(outcome)
                    if matches!(
                        outcome.as_str(),
                        "switched" | "focused" | "waiting" | "unchanged" | "busy"
                    ) => {}
                Ok(_) => {
                    active = None;
                    status = tr!(
                        "KWin rejected the switch · paused",
                        "KWin відхилив перемикання · пауза"
                    )
                    .into();
                }
                Err(error) => {
                    active = None;
                    status = format!("{error:#}");
                }
            }
        }
    }
    drop(active);
    tray.shutdown();
    Ok(())
}

fn finish_trace(
    tray: &ksni::blocking::Handle<Tray>,
    trace: &mut Option<focus_trace::FocusTrace>,
    reason: &str,
) {
    let Some(recorder) = trace.take() else { return };
    let (label, notification) = match recorder.finish(reason) {
        Ok(path) => (
            if reason == "completed" {
                tr!("Diagnostics recording saved", "Запис діагностики збережено")
            } else {
                tr!(
                    "Partial diagnostics recording saved",
                    "Частковий запис діагностики збережено"
                )
            },
            tr_format!(
                "Diagnostics saved\n{}",
                "Діагностику збережено\n{}",
                path.display()
            ),
        ),
        Err(error) => (
            tr!(
                "Could not save diagnostics",
                "Помилка збереження діагностики"
            ),
            tr_format!(
                "Could not save diagnostics. {error:#}",
                "Не вдалося зберегти діагностику. {error:#}"
            ),
        ),
    };
    tray.update(|tray| tray.trace_result = Some(label.into()));
    focus_trace::notify(&notification);
}

fn main() -> Result<()> {
    let preference = config_path()
        .and_then(|path| sensitivity::load(&path.with_file_name("sensitivity.json")))
        .ok()
        .and_then(|settings| settings.language);
    language::initialize(preference);

    let mut args = env::args().skip(1);
    let mut device = "/dev/video0".to_owned();
    let mut mode = None;
    let mut diagnostics = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--diagnostics" => diagnostics = true,
            "--camera" => {
                device = args.next().context(tr!(
                    "Specify a camera path after --camera",
                    "Вкажи шлях до камери після --camera"
                ))?
            }
            "--check" | "--probe-camera" | "--calibrate" | "--sensitivity" | "--vertical-test"
            | "--check-image"
                if mode.is_none() =>
            {
                mode = Some(arg);
                break;
            }
            "--help" | "-h" => {
                println!(
                    "wayland-glance [--camera /dev/video0] [--diagnostics] [--check | --probe-camera | --calibrate | --sensitivity | --vertical-test | --check-image FILE]"
                );
                return Ok(());
            }
            _ => bail!(tr_format!(
                "Unknown argument {arg}",
                "Невідомий аргумент {arg}"
            )),
        }
    }
    let image = if mode.as_deref() == Some("--check-image") {
        Some(
            args.next()
                .context(tr!("Specify an image file", "Вкажи файл зображення"))?,
        )
    } else {
        None
    };
    ensure!(
        args.next().is_none(),
        tr!("Unexpected extra arguments", "Зайві аргументи")
    );
    match mode.as_deref() {
        Some("--check-image") => camera::check_image(image.as_deref().unwrap()),
        Some("--probe-camera") => {
            let mut camera = Camera::open(&device)?;
            let mut face = false;
            for _ in 0..12 {
                face |= camera.read()?.is_some();
            }
            let (width, height) = camera.dimensions();
            let detection = tr_format!(
                "{device} · {width}×{height} · gaze features {}",
                "{device} · {width}×{height} · ознаки погляду {}",
                if face {
                    tr!("detected", "розпізнано")
                } else {
                    tr!("unavailable", "відсутні")
                }
            );
            println!("{detection}");
            Ok(())
        }
        Some("--check" | "--calibrate" | "--sensitivity" | "--vertical-test") => {
            let bus = Connection::session()?;
            let layout = Desktop::new(&bus)?.load(&bus)?;
            let outputs = gaze::layout(&layout)?;
            if mode.as_deref() == Some("--check") {
                for output in outputs {
                    println!(
                        "{} · {}×{} · ({}, {})",
                        output.name, output.width, output.height, output.x, output.y
                    );
                }
                Ok(())
            } else if mode.as_deref() == Some("--vertical-test") {
                let model = load_calibration(&config_path()?)?
                    .context(tr!("Calibration required", "Потрібне калібрування"))?;
                calibrate::vertical_test(device, outputs, model)
            } else if mode.as_deref() == Some("--sensitivity") {
                sensitivity::edit(config_path()?.with_file_name("sensitivity.json"), outputs)
            } else {
                calibrate::run(device, outputs, config_path()?)
            }
        }
        _ => run(&device, diagnostics),
    }
}

#[cfg(test)]
mod tray_tests {
    use super::*;
    use ksni::Tray as _;

    #[test]
    fn ordinary_menu_shows_only_actions_and_keeps_diagnostics_opt_in() {
        let (actions, _receiver) = mpsc::channel();
        let mut tray = Tray {
            actions,
            status: tr!("Tracking active", "Стеження активне").into(),
            tracking: true,
            dialog_open: false,
            trace_open: false,
            trace_result: Some(tr!("Diagnostics saved", "Діагностику збережено").into()),
            diagnostics: false,
        };
        assert_eq!(tray.menu().len(), 4);
        tray.diagnostics = true;
        assert_eq!(tray.menu().len(), 7);
        tray.diagnostics = false;
        tray.status = tr!("Calibration required", "Потрібне калібрування").into();
        assert_eq!(tray.menu().len(), 5);
    }
}
