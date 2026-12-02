use std::{
    env, fs,
    io::{BufWriter, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};

use crate::language::tr;

use crate::gaze::{Observation, Output, Prediction};

pub fn state_dir() -> Result<PathBuf> {
    let state = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|dir| PathBuf::from(dir).join(".local/state")))
        .context(tr!(
            "Could not locate the diagnostics directory",
            "Не вдалося знайти каталог для діагностики"
        ))?;
    Ok(state.join("wayland-glance"))
}

pub fn report_path(stem: &str, extension: &str) -> Result<PathBuf> {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    Ok(state_dir()?.join(format!("{stem}-{timestamp}.{extension}")))
}

pub struct FocusTrace {
    file: BufWriter<fs::File>,
    path: PathBuf,
    started: Instant,
}

impl FocusTrace {
    pub fn start(layout: &str) -> Result<Self> {
        let path = report_path("focus", "jsonl")?;
        fs::create_dir_all(path.parent().context(tr!(
            "Missing diagnostics directory",
            "Немає каталогу діагностики"
        ))?)?;
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        let mut trace = Self {
            file: BufWriter::new(file),
            path,
            started: Instant::now(),
        };
        let outputs: Value = serde_json::from_str(layout)?;
        trace.line(
            &json!({"event": "start", "version": 1, "duration_ms": 15_000, "outputs": outputs}),
        )?;
        Ok(trace)
    }

    pub fn expired(&self) -> bool {
        self.started.elapsed() >= Duration::from_secs(15)
    }

    fn line(&mut self, value: &Value) -> Result<()> {
        serde_json::to_writer(&mut self.file, value)?;
        self.file.write_all(b"\n")?;
        Ok(())
    }

    pub fn sample(
        &mut self,
        camera_detection: bool,
        projected: Option<(f64, f64)>,
        raw: Option<Prediction<'_>>,
        adjusted: Option<Prediction<'_>>,
        kwin: &Value,
    ) -> Result<()> {
        let point = |prediction: Prediction<'_>| json!({ "output": prediction.output, "x": prediction.point.0, "y": prediction.point.1 });
        self.line(&json!({
            "event": "sample",
            "ms": self.started.elapsed().as_millis(),
            "gaze_state": if !camera_detection { "no_camera_detection" }
                else if projected.is_none() { "projection_rejected" }
                else if raw.is_none() { "projected_outside_outputs" }
                else if adjusted.is_none() { "sensitivity_outside_outputs" }
                else { "point" },
            "projected": projected,
            "raw": raw.map(point),
            "adjusted": adjusted.map(point),
            "kwin": kwin,
        }))
    }

    pub fn finish(mut self, reason: &str) -> Result<PathBuf> {
        self.line(
            &json!({"event": "end", "ms": self.started.elapsed().as_millis(), "reason": reason}),
        )?;
        self.file.flush()?;
        Ok(self.path)
    }
}

#[derive(Serialize)]
pub struct CorrectionSample {
    #[serde(skip)]
    pub captured: Instant,
    pub observation: Option<Observation>,
    pub projected: Option<(f64, f64)>,
    pub adjusted: Option<(f64, f64)>,
    pub effective: Option<(f64, f64)>,
    pub corrected: bool,
}

pub struct Correction {
    started: Instant,
    kwin_reason: String,
    sample: Option<CorrectionSample>,
}

impl Correction {
    pub fn start(sample: Option<CorrectionSample>, kwin_reason: String) -> Self {
        let started = Instant::now();
        Self {
            started,
            kwin_reason,
            sample: sample.filter(|sample| {
                started.duration_since(sample.captured) <= Duration::from_millis(500)
            }),
        }
    }

    pub fn expired(&self) -> bool {
        self.started.elapsed() >= Duration::from_secs(10)
    }

    pub fn example(&self) -> Option<(Observation, Option<(f64, f64)>)> {
        let sample = self.sample.as_ref()?;
        Some((sample.observation?, sample.adjusted))
    }

    pub fn save(self, point: (f64, f64), outputs: &[Output]) -> Result<PathBuf> {
        let output = outputs
            .iter()
            .find_map(|output| output.at(point))
            .context(tr!(
                "The click was outside the monitor layout",
                "Клік поза межами розкладки моніторів"
            ))?;
        let path = report_path("correction", "json")?;
        crate::save_json(
            &path,
            &json!({
                "version": 1,
                "target": {"output": output, "x": point.0, "y": point.1},
                "outputs": outputs,
                "kwin_reason": self.kwin_reason,
                "sample": self.sample,
                "sample_age_ms": self.sample.as_ref().map(|sample| self.started.duration_since(sample.captured).as_millis()),
            }),
        )?;
        Ok(path)
    }
}

pub fn notify(message: &str) {
    eprintln!("Wayland Glance · {message}");
    let message = message.to_owned();
    std::thread::spawn(move || {
        let _ = Command::new("notify-send")
            .args(["Wayland Glance", &message])
            .status();
    });
}
