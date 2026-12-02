use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::mpsc::{Receiver, TryRecvError, sync_channel},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use gtk4::{self as gtk, gdk, glib, prelude::*};
use serde::Serialize;

use crate::{
    camera::{Camera, PreviewFrame},
    gaze::{Calibration, CalibrationQuality, DistanceProfile, HEAD_X, Observation, Output, Target},
    language::{tr, tr_format},
};

const CENTER: (f64, f64) = (0.5, 0.5);
const POINTS: [(f64, f64); 5] = [(0.2, 0.2), (0.8, 0.2), CENTER, (0.2, 0.8), (0.8, 0.8)];
const MIN_HEAD_SHIFT: f64 = 0.035;
const FRAMES: usize = 14;
const SETTLE: Duration = Duration::from_millis(700);
const PREVIEW_DELAY: Duration = Duration::from_millis(550);

struct CaptureFrame {
    observation: Option<Observation>,
    preview: PreviewFrame,
}

struct Screen {
    monitor: gdk::Monitor,
    window: gtk::Window,
    drawing: gtk::DrawingArea,
    label: gtk::Label,
    countdown: gtk::Label,
    start: gtk::Button,
    preview: gtk::Box,
    picture: gtk::Picture,
    framing_status: gtk::Label,
    point: Rc<Cell<Option<(f64, f64)>>>,
}

impl Screen {
    fn show_countdown(&self, digit: &str) {
        if self.countdown.text() != digit {
            self.countdown.set_markup(&format!(
                "<span size=\"98304\" weight=\"bold\" foreground=\"#ffffff\">{digit}</span>"
            ));
        }
        self.countdown.set_visible(true);
    }

    fn show_preview(&self, frame: CaptureFrame) {
        let detected = frame.observation.is_some();
        let PreviewFrame { width, height, bgr } = frame.preview;
        let bytes = glib::Bytes::from_owned(bgr);
        let texture = gdk::MemoryTexture::new(
            width,
            height,
            gdk::MemoryFormat::B8g8r8,
            &bytes,
            width as usize * 3,
        );
        self.picture.set_paintable(Some(&texture));
        self.framing_status.set_text(if detected {
            tr!("Both eyes detected", "Обидва ока розпізнано")
        } else {
            tr!(
                "Both eyes must be visible. Move back into the frame.",
                "Потрібно бачити обидва ока. Повернись у кадр.",
            )
        });
        self.preview.set_visible(true);
        let ready_to_start = detected && self.start.is_visible() && !self.start.is_sensitive();
        self.start.set_sensitive(detected);
        if ready_to_start {
            self.start.grab_focus();
        }
    }

    fn hide_preview(&self) {
        self.preview.set_visible(false);
        self.picture.set_paintable(None::<&gdk::Texture>);
    }
}

fn screens(outputs: &[Output], loop_: &glib::MainLoop) -> Result<Vec<Screen>> {
    let display = gdk::Display::default().context(tr!(
        "Wayland display unavailable",
        "Wayland-дисплей недоступний"
    ))?;
    let monitors: Vec<_> = display
        .monitors()
        .iter::<gdk::Monitor>()
        .collect::<Result<_, _>>()?;
    outputs
        .iter()
        .map(|output| {
            let monitor = monitors
                .iter()
                .find(|monitor| monitor.connector().as_deref() == Some(&output.name))
                .with_context(|| {
                    tr_format!(
                        "GTK could not find monitor {}",
                        "GTK не знайшов монітор {}",
                        output.name
                    )
                })?
                .clone();
            let window = gtk::Window::builder()
                .title(tr!(
                    "Wayland Glance calibration",
                    "Калібрування Wayland Glance"
                ))
                .build();
            let drawing = gtk::DrawingArea::builder()
                .hexpand(true)
                .vexpand(true)
                .build();
            let point = Rc::new(Cell::new(None::<(f64, f64)>));
            let draw_point = point.clone();
            drawing.set_draw_func(move |_, ctx, width, height| {
                ctx.set_source_rgb(0.06, 0.08, 0.11);
                let _ = ctx.paint();
                if let Some((x, y)) = draw_point.get() {
                    let x = x * f64::from(width);
                    let y = y * f64::from(height);
                    ctx.arc(x, y, 13.0, 0.0, std::f64::consts::TAU);
                    ctx.set_source_rgb(0.25, 0.80, 1.0);
                    let _ = ctx.fill();
                    ctx.arc(x, y, 3.0, 0.0, std::f64::consts::TAU);
                    ctx.set_source_rgb(1.0, 1.0, 1.0);
                    let _ = ctx.fill();
                }
            });
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&drawing));
            let instructions = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(12)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Start)
                .margin_top(30)
                .build();
            let label = gtk::Label::builder().wrap(true).max_width_chars(72).build();
            label.add_css_class("heading");
            let start = gtk::Button::with_label(tr!("Start", "Почати"));
            start.set_halign(gtk::Align::Center);
            let picture = gtk::Picture::builder()
                .width_request(200)
                .height_request(112)
                .halign(gtk::Align::Center)
                .content_fit(gtk::ContentFit::Contain)
                .build();
            let framing_status = gtk::Label::builder().wrap(true).max_width_chars(42).build();
            let preview = gtk::Box::new(gtk::Orientation::Vertical, 4);
            preview.append(&picture);
            preview.append(&framing_status);
            preview.set_visible(false);
            instructions.append(&label);
            instructions.append(&preview);
            instructions.append(&start);
            overlay.add_overlay(&instructions);
            let countdown = gtk::Label::builder()
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .visible(false)
                .build();
            overlay.add_overlay(&countdown);
            window.set_child(Some(&overlay));
            let closing = loop_.clone();
            window.connect_close_request(move |_| {
                closing.quit();
                glib::Propagation::Proceed
            });
            let keys = gtk::EventControllerKey::new();
            let escaping = loop_.clone();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    escaping.quit();
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            window.add_controller(keys);
            Ok(Screen {
                monitor,
                window,
                drawing,
                label,
                countdown,
                start,
                preview,
                picture,
                framing_status,
                point,
            })
        })
        .collect()
}

fn present(screen: &Screen) {
    screen.window.fullscreen_on_monitor(&screen.monitor);
    screen.window.present();
}

// The first field preserves the distance labels used in version 1 diagnostics.
fn distances() -> [(&'static str, &'static str, &'static str); 3] {
    [
        (
            "Близько",
            tr!("Near", "Близько"),
            tr!(
                "Sit closer to the camera. Keep both eyes in frame.",
                "Сядь ближче до камери. Обидва ока мають лишатися в кадрі.",
            ),
        ),
        (
            "Середньо",
            tr!("Medium", "Середньо"),
            tr!(
                "Move back to your usual working distance.",
                "Відсунься на звичну робочу відстань."
            ),
        ),
        (
            "Далеко",
            tr!("Far", "Далеко"),
            tr!(
                "Move farther back, as you would when leaning back in your chair.",
                "Відсунься ще далі, як коли сидиш відкинувшись.",
            ),
        ),
    ]
}

fn show_screen(screens: &[Screen], screen: &Screen) {
    if !screen.window.is_visible() {
        present(screen);
    }
    for other in screens {
        if other.window != screen.window {
            other.window.set_visible(false);
        }
    }
}

fn prompt(screens: &[Screen], distance: usize, problem: Option<&str>) {
    let first = &screens[0];
    let distances = distances();
    let (_, name, instruction) = distances[distance];
    let message = problem.unwrap_or(instruction);
    first.point.set(None);
    first.drawing.queue_draw();
    first.label.set_text(&tr_format!(
        "{}/{} · {name}\n{message} When ready, click Start. Press Esc to cancel.",
        "{}/{} · {name}\n{message} Коли сядеш, натисни «Почати». Esc скасовує.",
        distance + 1,
        distances.len()
    ));
    first.hide_preview();
    first.start.set_sensitive(false);
    first.start.set_visible(true);
    show_screen(screens, first);
    first.start.grab_focus();
}

fn capture(device: String) -> Receiver<Result<CaptureFrame>> {
    let (tx, rx) = sync_channel::<Result<CaptureFrame>>(1);

    thread::spawn(move || {
        let capture = || -> Result<()> {
            let mut camera = Camera::open(&device)?;
            loop {
                let observation = camera.read()?;
                let preview = camera.preview()?;
                match tx.try_send(Ok(CaptureFrame {
                    observation,
                    preview,
                })) {
                    Ok(()) | Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                    Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return Ok(()),
                }
                thread::sleep(Duration::from_millis(32));
            }
        };
        if let Err(error) = capture() {
            let _ = tx.send(Err(error));
        }
    });
    rx
}

fn show_quality(screen: &Screen, qualities: &[(&str, &str, Option<CalibrationQuality>)]) {
    let mut lines = vec![
        tr!(
            "Calibration saved. Accuracy on held-out targets",
            "Калібрування збережено. Перевірка на пропущених точках"
        )
        .into(),
    ];
    for (_, distance, quality) in qualities {
        let Some(quality) = quality else {
            lines.push(tr_format!(
                "{distance} · accuracy could not be measured",
                "{distance} · оцінку якості не вдалося отримати"
            ));
            continue;
        };
        let error = |value: Option<f64>| {
            value.map_or_else(|| "—".into(), |px| tr_format!("{px:.0} px", "{px:.0} пкс"))
        };
        lines.push(tr_format!("{distance} · X {} · Y {}\nEyes detected in {}/{} frames · gaze estimates {}/{} · within screen bounds {}", "{distance} · X {} · Y {}\nОчі {}/{} кадрів · оцінки {}/{} · у межах екранів {}",
            error(quality.mean_absolute_x_px),
            error(quality.mean_absolute_y_px),
            quality.eye_detections,
            quality.camera_frames,
            quality.projections,
            quality.eye_detections,
            quality.in_layout
        ));
    }
    let distances: Vec<_> = qualities
        .iter()
        .map(|(id, _, quality)| serde_json::json!({ "distance": id, "quality": quality }))
        .collect();
    let saved = crate::focus_trace::report_path("calibration-quality", "json").and_then(|path| {
        crate::save_json(
            &path,
            &serde_json::json!({
                "version": 1, "method": "leave_one_target_out", "error": "mean_absolute",
                "distances": distances,
            }),
        )
    });
    if let Err(error) = saved {
        eprintln!("{error:#}");
        lines.push(
            tr!(
                "Could not save the accuracy report.",
                "Не вдалося зберегти звіт якості у файл."
            )
            .into(),
        );
    }
    screen.label.set_text(&lines.join("\n\n"));
    screen.start.set_label(tr!("Done", "Готово"));
    screen.start.set_sensitive(true);
    screen.start.set_visible(true);
    screen.start.grab_focus();
}

fn countdown_digit(elapsed: Duration) -> Option<&'static str> {
    match elapsed.as_secs() {
        0 => Some("3"),
        1 => Some("2"),
        2 => Some("1"),
        _ => None,
    }
}

fn median_head_x(target: &Target) -> f64 {
    let mut positions: Vec<_> = target.frames.iter().map(|frame| frame[HEAD_X]).collect();
    median(&mut positions).expect("completed calibration target has frames")
}

fn head_is_shifted(head_x: f64, neutral: f64, first_side: Option<f64>) -> bool {
    let offset = head_x - neutral;
    offset.abs() >= MIN_HEAD_SHIFT
        && first_side.is_none_or(|first| offset * (first - neutral) < 0.0)
}

pub fn run(camera: String, outputs: Vec<Output>, path: PathBuf) -> Result<()> {
    gtk::init().context(tr!(
        "Could not open the calibration window",
        "Не вдалося відкрити вікно калібрування"
    ))?;
    let loop_ = glib::MainLoop::new(None, false);
    let screens = screens(&outputs, &loop_)?;
    let mut targets: Vec<_> = (0..outputs.len())
        .flat_map(|output| {
            POINTS.into_iter().map(move |position| Target {
                output,
                position,
                frames: Vec::new(),
            })
        })
        .collect();
    let anchor_output = outputs
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.y.total_cmp(&b.y))
        .map_or(0, |(index, _)| index);
    let neutral_target = targets
        .iter()
        .position(|target| target.output == anchor_output && target.position == CENTER)
        .expect("the anchor monitor has a center target");
    let first_side = targets.len();
    targets.extend((0..2).map(|_| Target {
        output: anchor_output,
        position: CENTER,
        frames: Vec::new(),
    }));
    let started = Rc::new(Cell::new(false));
    let done = Rc::new(Cell::new(false));
    for (index, screen) in screens.iter().enumerate() {
        let started = started.clone();
        let done = done.clone();
        let loop_ = loop_.clone();
        screen.start.connect_clicked(move |button| {
            if done.get() {
                loop_.quit();
            } else if index == 0 {
                started.set(true);
                button.set_visible(false);
            }
        });
    }
    prompt(&screens, 0, None);

    let rx = capture(camera.clone());

    let result = Rc::new(RefCell::new(Err(anyhow!(tr!(
        "Calibration canceled",
        "Калібрування скасовано"
    )))));
    let keep_result = result.clone();
    let mut index = 0;
    let distances = distances();
    let mut profiles = Vec::with_capacity(distances.len());
    let mut qualities = Vec::with_capacity(distances.len());
    let mut camera_frames = 0;

    let mut sizes = Vec::with_capacity(targets.len() * FRAMES);
    let mut announced = None;
    let mut switch_countdown = None;
    let mut point_start = Instant::now();
    let mut last_detection = point_start;
    let mut lateral_reference = None;
    let interval = glib::timeout_add_local(Duration::from_millis(60), move || {
        let screen = &screens[targets[index].output];
        let frame = match rx.try_recv() {
            Ok(Ok(frame)) => Some(frame),
            Ok(Err(error)) => {
                screen.label.set_text(&tr_format!(
                    "{error:#}. Press Esc.",
                    "{error:#}. Натисни Esc."
                ));
                screen.hide_preview();
                screen.countdown.set_visible(false);
                screen.start.set_visible(false);
                *keep_result.borrow_mut() = Err(error);
                return glib::ControlFlow::Break;
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => return glib::ControlFlow::Break,
        };
        if !started.get() {
            if let Some(frame) = frame {
                screen.show_preview(frame);
            }
            return glib::ControlFlow::Continue;
        }
        let (distance_id, distance, _) = distances[profiles.len()];
        let side_instruction = match index.checked_sub(first_side) {
            Some(0) => Some(tr!(
                "Keep looking at the dot. Shift your head slightly left without changing distance.",
                "Дивись на точку. Трохи змісти голову вліво, зберігаючи відстань.",
            )),
            Some(_) => Some(tr!(
                "Keep looking at the dot. Shift your head to the other side of your usual position.",
                "Дивись на точку. Змісти голову вправо від звичного положення.",
            )),
            None => None,
        };
        if announced != Some(index) {
            for screen in &screens {
                screen.hide_preview();
            }
            screen.start.set_visible(false);
            let switching_outputs = index > 0 && targets[index - 1].output != targets[index].output;
            screen
                .point
                .set((!switching_outputs).then_some(targets[index].position));
            screen.drawing.queue_draw();
            let instruction = side_instruction.unwrap_or(tr!(
                "Stay at this distance and look at the dot.",
                "Залишайся на цій відстані та дивись на точку.",
            ));
            screen.label.set_text(&format!(
                "{distance} · {}/{}\n{instruction}",
                index + 1,
                targets.len()
            ));
            lateral_reference = side_instruction.map(|_| {
                let neutral = median_head_x(&targets[neutral_target]);
                let previous = (index > first_side).then(|| median_head_x(&targets[first_side]));
                (neutral, previous)
            });
            show_screen(&screens, screen);
            point_start = Instant::now();
            last_detection = point_start;
            if switching_outputs {
                screen.show_countdown("3");
                switch_countdown = Some(point_start);
            }
            announced = Some(index);
            return glib::ControlFlow::Continue;
        }
        if let Some(started_at) = switch_countdown {
            if let Some(digit) = countdown_digit(started_at.elapsed()) {
                screen.show_countdown(digit);
            } else {
                screen.countdown.set_visible(false);
                screen.point.set(Some(targets[index].position));
                screen.drawing.queue_draw();
                point_start = Instant::now();
                last_detection = point_start;
                switch_countdown = None;
            }
            return glib::ControlFlow::Continue;
        }
        if let Some(frame) = frame {
            if let Some(observation) = frame.observation {
                last_detection = Instant::now();
                if screen.preview.is_visible() {
                    screen.hide_preview();
                    point_start = last_detection;
                }
                if let Some((neutral, first)) = lateral_reference
                    && !head_is_shifted(observation.feature[HEAD_X], neutral, first)
                {
                    point_start = last_detection;
                    camera_frames -= targets[index].frames.len();
                    targets[index].frames.clear();
                    screen
                        .label
                        .set_text(side_instruction.expect("lateral target has instructions"));
                    return glib::ControlFlow::Continue;
                }
                if point_start.elapsed() >= SETTLE {
                    camera_frames += 1;
                    targets[index].frames.push(observation.feature);
                    if lateral_reference.is_none() {
                        sizes.push(observation.face_size);
                    }
                    screen.label.set_text(&tr_format!(
                        "{distance} · dot {}/{} · {}%",
                        "{distance} · точка {}/{} · {}%",
                        index + 1,
                        targets.len(),
                        targets[index].frames.len() * 100 / FRAMES,
                    ));
                }
            } else {
                if point_start.elapsed() >= SETTLE {
                    camera_frames += 1;
                }
                if last_detection.elapsed() >= PREVIEW_DELAY {
                    if lateral_reference.is_some() {
                        camera_frames -= targets[index].frames.len();
                        targets[index].frames.clear();
                    }
                    screen.show_preview(frame);
                }
            }
        }
        if targets[index].frames.len() == FRAMES {
            index += 1;
            if index == targets.len() {
                let profile = DistanceProfile::fit(
                    &camera,
                    outputs.clone(),
                    &targets,
                    std::mem::take(&mut sizes),
                    profiles.last(),
                );
                let error = match profile {
                    Ok(profile) => {
                        let quality = profile
                            .quality(&targets, camera_frames)
                            .map_err(|error| {
                                eprintln!("{error:#}");
                            })
                            .ok();
                        qualities.push((distance_id, distance, quality));
                        profiles.push(profile);
                        if profiles.len() == distances.len() {
                            let completed = std::mem::take(&mut profiles)
                                .try_into()
                                .unwrap_or_else(|_| {
                                    unreachable!("all distance profiles were collected")
                                });
                            let model = Calibration::with_distances(completed);
                            let saved = crate::save_calibration(&path, &model);
                            if let Err(ref error) = saved {
                                screen.point.set(None);
                                screen.drawing.queue_draw();
                                screen.label.set_text(&tr_format!(
                                    "{error:#}. Press Esc.",
                                    "{error:#}. Натисни Esc."
                                ));
                            } else {
                                screen.point.set(None);
                                screen.drawing.queue_draw();
                                done.set(true);
                                show_quality(screen, &qualities);
                            }
                            *keep_result.borrow_mut() = saved;
                            return glib::ControlFlow::Break;
                        }
                        None
                    }
                    Err(error) => Some(format!("{error:#}")),
                };
                for target in &mut targets {
                    target.frames.clear();
                }
                index = 0;
                camera_frames = 0;
                announced = None;
                started.set(false);
                prompt(&screens, profiles.len(), error.as_deref());
            }
        }
        glib::ControlFlow::Continue
    });
    loop_.run();
    if glib::MainContext::default()
        .find_source_by_id(&interval)
        .is_some()
    {
        interval.remove();
    }
    result.replace(Ok(()))
}

fn poses() -> [(&'static str, &'static str); 3] {
    [
        (
            "normal",
            tr!(
                "Sit at your usual height and distance.",
                "Сядь на звичній висоті й відстані."
            ),
        ),
        (
            "higher",
            tr!(
                "Raise your head slightly. Keep the same distance from the camera.",
                "Підніми голову трохи вище. Збережи відстань до камери.",
            ),
        ),
        (
            "lower",
            tr!(
                "Lower your head slightly. Keep the same distance from the camera.",
                "Опусти голову трохи нижче за звичне положення. Збережи відстань.",
            ),
        ),
    ]
}

const VERTICAL_SAMPLE: Duration = Duration::from_millis(2200);

#[derive(Default)]
struct VerticalSamples {
    eye_height: Vec<f64>,
    face_size: Vec<f64>,
    errors: Vec<f64>,
    outside: usize,
}

#[derive(Serialize)]
struct VerticalSummary {
    pose: &'static str,
    detections: usize,
    projections: usize,
    outside_screen: usize,
    median_eye_y_percent: f64,
    median_face_size: f64,
    median_error_y_px: Option<f64>,
}

fn median(values: &mut [f64]) -> Option<f64> {
    values.sort_unstable_by(f64::total_cmp);
    let middle = values.len() / 2;
    let upper = *values.get(middle)?;
    if values.len().is_multiple_of(2) {
        Some(f64::midpoint(values[middle - 1], upper))
    } else {
        Some(upper)
    }
}

impl VerticalSamples {
    fn observe(
        &mut self,
        model: &Calibration,
        frame: &Observation,
        output: &Output,
        target_y: f64,
    ) {
        self.eye_height.push(frame.head_y() * 100.0);
        self.face_size.push(frame.face_size);
        if let Some(point) = model.estimate(frame) {
            self.errors.push(point.1 - target_y);
            self.outside += usize::from(output.at(point).is_none());
        }
    }

    fn summarize(mut self, pose: &'static str) -> Option<VerticalSummary> {
        if self.eye_height.len() < 8 {
            return None;
        }
        Some(VerticalSummary {
            pose,
            detections: self.eye_height.len(),
            projections: self.errors.len(),
            outside_screen: self.outside,
            median_eye_y_percent: median(&mut self.eye_height)?,
            median_face_size: median(&mut self.face_size)?,
            median_error_y_px: median(&mut self.errors),
        })
    }
}

pub fn vertical_test(camera: String, outputs: Vec<Output>, model: Calibration) -> Result<()> {
    ensure!(
        model.matches(&camera, &outputs),
        tr!(
            "Calibration is required for this camera and monitor layout",
            "Потрібне калібрування для цієї камери й розкладки"
        )
    );
    gtk::init().context(tr!(
        "Could not open the vertical test",
        "Не вдалося відкрити тест вертикалі"
    ))?;
    let loop_ = glib::MainLoop::new(None, false);
    let output = outputs
        .into_iter()
        .max_by(|a, b| a.point((0.5, 0.5)).1.total_cmp(&b.point((0.5, 0.5)).1))
        .context(tr!("No lower monitor found", "Немає нижнього монітора"))?;
    let mut screens = screens(std::slice::from_ref(&output), &loop_)?;
    let screen = screens.pop().context(tr!(
        "Could not create the test window",
        "Не вдалося створити вікно тесту"
    ))?;
    screen.window.set_title(Some(tr!(
        "Vertical test · Wayland Glance",
        "Тест вертикалі · Wayland Glance"
    )));
    let marker = (0.5, 0.5);
    let target = output.point(marker);
    screen.point.set(Some(marker));
    let clicked_at = Rc::new(Cell::new(None));
    let done = Rc::new(Cell::new(false));
    screen.start.connect_clicked({
        let clicked_at = clicked_at.clone();
        let done = done.clone();
        let loop_ = loop_.clone();
        let preview = screen.preview.clone();
        let picture = screen.picture.clone();
        move |button| {
            if done.get() {
                loop_.quit();
            } else {
                clicked_at.set(Some(Instant::now()));
                preview.set_visible(false);
                picture.set_paintable(None::<&gdk::Texture>);
                button.set_visible(false);
            }
        }
    });
    let poses = poses();
    let prompt = move |screen: &Screen, phase: usize, retry: bool| {
        let prefix = if retry {
            tr!(
                "The camera collected too few samples. Try again.\n",
                "Камера дала замало вимірів. Спробуй ще раз.\n"
            )
        } else {
            ""
        };
        screen.label.set_text(&tr_format!(
            "{prefix}{}/{} · {}\nClick Start and look at the blue dot.",
            "{prefix}{}/{} · {}\nНатисни «Почати» і дивись на блакитну точку.",
            phase + 1,
            poses.len(),
            poses[phase].1,
        ));
        screen.hide_preview();
        screen.start.set_sensitive(false);
        screen.start.set_visible(true);
        screen.start.grab_focus();
    };
    present(&screen);
    prompt(&screen, 0, false);
    let rx = capture(camera);
    let result = Rc::new(RefCell::new(Err(anyhow!(tr!(
        "Vertical test canceled",
        "Тест вертикалі скасовано"
    )))));
    let keep_result = result.clone();
    let mut summaries = Vec::with_capacity(poses.len());
    let mut samples = VerticalSamples::default();
    let mut last_detection = Instant::now();
    let interval = glib::timeout_add_local(Duration::from_millis(60), move || {
        let frame = match rx.try_recv() {
            Ok(Ok(frame)) => frame,
            Ok(Err(error)) => {
                screen.label.set_text(&tr_format!(
                    "{error:#}. Press Esc.",
                    "{error:#}. Натисни Esc."
                ));
                screen.hide_preview();
                screen.start.set_visible(false);
                *keep_result.borrow_mut() = Err(error);
                return glib::ControlFlow::Break;
            }
            Err(TryRecvError::Empty) => return glib::ControlFlow::Continue,
            Err(TryRecvError::Disconnected) => return glib::ControlFlow::Break,
        };
        let Some(started) = clicked_at.get() else {
            screen.show_preview(frame);
            return glib::ControlFlow::Continue;
        };
        let Some(observation) = frame.observation else {
            if last_detection.max(started).elapsed() >= PREVIEW_DELAY {
                screen.show_preview(frame);
            }
            return glib::ControlFlow::Continue;
        };
        last_detection = Instant::now();
        if screen.preview.is_visible() {
            screen.hide_preview();
            samples = VerticalSamples::default();
            clicked_at.set(Some(last_detection));
            return glib::ControlFlow::Continue;
        }
        let elapsed = started.elapsed();
        if elapsed < SETTLE {
            screen.label.set_text(tr!(
                "Look at the dot and hold your head still.",
                "Дивись на точку й утримуй положення голови."
            ));
            return glib::ControlFlow::Continue;
        }
        let recording = elapsed - SETTLE;
        if recording < VERTICAL_SAMPLE {
            samples.observe(&model, &observation, &output, target.1);
            screen.label.set_text(&tr_format!(
                "Look at the dot · {}%",
                "Дивись на точку · {}%",
                recording.as_millis() * 100 / VERTICAL_SAMPLE.as_millis()
            ));
            return glib::ControlFlow::Continue;
        }

        clicked_at.set(None);
        let phase = summaries.len();
        let Some(summary) = std::mem::take(&mut samples).summarize(poses[phase].0) else {
            prompt(&screen, phase, true);
            return glib::ControlFlow::Continue;
        };
        summaries.push(summary);
        if summaries.len() < poses.len() {
            prompt(&screen, summaries.len(), false);
            return glib::ControlFlow::Continue;
        }

        let saved = (|| -> Result<()> {
            let path = crate::focus_trace::report_path("vertical", "json")?;
            let report = serde_json::json!({
                "version": 1, "output": output, "target": target, "poses": summaries,
            });
            crate::save_json(&path, &report)?;
            screen.label.set_text(tr!(
                "Vertical test saved. Click Done.",
                "Тест вертикалі збережено. Натисни «Готово»."
            ));
            screen.start.set_label(tr!("Done", "Готово"));
            screen.start.set_sensitive(true);
            screen.start.set_visible(true);
            screen.start.grab_focus();
            done.set(true);
            Ok(())
        })();
        if let Err(ref error) = saved {
            screen.label.set_text(&tr_format!(
                "Could not save the test. {error:#}. Press Esc.",
                "Не вдалося зберегти тест. {error:#}. Натисни Esc."
            ));
        }
        screen.point.set(None);
        screen.drawing.queue_draw();
        *keep_result.borrow_mut() = saved;
        glib::ControlFlow::Break
    });
    loop_.run();
    if glib::MainContext::default()
        .find_source_by_id(&interval)
        .is_some()
    {
        interval.remove();
    }
    result.replace(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_countdown_shows_three_seconds_without_a_zero() {
        assert_eq!(countdown_digit(Duration::ZERO), Some("3"));
        assert_eq!(countdown_digit(Duration::from_millis(999)), Some("3"));
        assert_eq!(countdown_digit(Duration::from_secs(1)), Some("2"));
        assert_eq!(countdown_digit(Duration::from_secs(2)), Some("1"));
        assert_eq!(countdown_digit(Duration::from_millis(2999)), Some("1"));
        assert_eq!(countdown_digit(Duration::from_secs(3)), None);
    }

    #[test]
    fn lateral_targets_require_two_opposite_shifts_in_camera_coordinates() {
        for first in [0.44, 0.56] {
            assert!(head_is_shifted(first, 0.50, None));
            assert!(!head_is_shifted(first, 0.50, Some(first)));
            assert!(head_is_shifted(1.0 - first, 0.50, Some(first)));
            assert!(!head_is_shifted(0.51, 0.50, Some(first)));
        }
    }

    #[test]
    fn vertical_report_keeps_rejected_counts_and_signed_error() {
        let samples = VerticalSamples {
            eye_height: vec![40.0; 8],
            face_size: vec![0.3; 8],
            errors: vec![300.0, -20.0, 100.0, 200.0],
            outside: 2,
        };
        let summary = samples.summarize("higher").unwrap();
        assert_eq!(summary.detections, 8);
        assert_eq!(summary.projections, 4);
        assert_eq!(summary.outside_screen, 2);
        assert_eq!(summary.median_error_y_px, Some(150.0));
        assert!(VerticalSamples::default().summarize("normal").is_none());
    }
}
