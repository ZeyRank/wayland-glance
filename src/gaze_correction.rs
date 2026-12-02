use std::{fs, io::ErrorKind, path::Path};

use anyhow::Result;
use serde::Deserialize;

use crate::{
    focus_trace::state_dir,
    gaze::{Calibration, HEAD_X, Observation, Output, Prediction, locate},
};

const MIN_EXAMPLES: usize = 3;
const MAX_REPORTS: usize = 64;
const POSE_RADIUS: f64 = 0.035;
const FACE_SIZE_FRACTION: f64 = 0.10;
const MATCH_RADIUS: f64 = 4.0;

#[derive(Deserialize)]
struct Report {
    version: u32,
    outputs: Vec<Output>,
    target: Target,
    sample: Option<Sample>,
}

#[derive(Deserialize)]
struct Target {
    output: String,
    x: f64,
    y: f64,
}

#[derive(Deserialize)]
struct Sample {
    observation: Option<Observation>,
    projected: Option<(f64, f64)>,
}

struct Example {
    output: usize,
    target: (f64, f64),
    pose: Observation,
}

fn pixel_distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

fn similar_pose(a: &Observation, b: &Observation) -> bool {
    (a.face_size - b.face_size).abs() <= b.face_size * FACE_SIZE_FRACTION
        && (a.feature[HEAD_X] - b.feature[HEAD_X]).abs() <= POSE_RADIUS
        && (a.head_y() - b.head_y()).abs() <= POSE_RADIUS
}

#[derive(Default)]
pub struct Corrections {
    examples: Vec<Example>,
}

impl Corrections {
    pub fn load(
        path: &Path,
        model: Option<&Calibration>,
        camera: &str,
        outputs: &[Output],
    ) -> Result<Self> {
        let mut corrections = Self::default();
        let Some(model) = model.filter(|model| model.matches(camera, outputs)) else {
            return Ok(corrections);
        };
        let calibrated = fs::metadata(path)?.modified()?;
        let entries = match fs::read_dir(state_dir()?) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(corrections),
            Err(error) => return Err(error.into()),
        };
        let mut reports: Vec<_> = entries
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("correction-") && name.ends_with(".json"))
            })
            .filter_map(|entry| {
                let modified = entry.metadata().ok()?.modified().ok()?;
                (modified >= calibrated).then_some((modified, entry.path()))
            })
            .collect();
        reports.sort_unstable();
        let first = reports.len().saturating_sub(MAX_REPORTS);
        for (_, path) in &reports[first..] {
            let Ok(bytes) = fs::read(path) else { continue };
            if let Ok(report) = serde_json::from_slice::<Report>(&bytes) {
                corrections.add(model, outputs, report);
            }
        }
        Ok(corrections)
    }

    fn add(&mut self, model: &Calibration, outputs: &[Output], report: Report) {
        if report.version != 1 || report.outputs != outputs {
            return;
        }
        let Some(Sample {
            observation: Some(pose),
            projected,
        }) = report.sample
        else {
            return;
        };
        let target = (report.target.x, report.target.y);
        let Some(output) = outputs.iter().position(|output| {
            output.name == report.target.output
                && locate(outputs, target).is_some_and(|hit| hit.output == output.name)
        }) else {
            return;
        };
        let same_calibration = match (projected, model.estimate(&pose)) {
            (Some(recorded), Some(replayed)) => pixel_distance(recorded, replayed) <= 1.0,
            (None, None) => true,
            _ => false,
        };
        if same_calibration {
            self.examples.push(Example {
                output,
                target,
                pose,
            });
        }
    }

    pub fn apply<'a>(
        &self,
        model: &Calibration,
        pose: &Observation,
        baseline: Option<Prediction<'a>>,
        outputs: &'a [Output],
    ) -> Option<Prediction<'a>> {
        let mut nearest: Vec<_> = self
            .examples
            .iter()
            .filter_map(|example| {
                if !similar_pose(pose, &example.pose) {
                    return None;
                }
                let distance = model.feature_distance(pose, &example.pose);
                (distance <= MATCH_RADIUS).then_some((example, distance))
            })
            .collect();
        nearest.sort_unstable_by(|(_, a), (_, b)| a.total_cmp(b));
        let supporters = nearest.get(..MIN_EXAMPLES)?;
        let output_index = supporters[0].0.output;
        let output = &outputs[output_index];
        let boundary = supporters[MIN_EXAMPLES - 1].1;
        if nearest
            .iter()
            .take_while(|(_, distance)| *distance <= boundary)
            .any(|(example, _)| example.output != output_index)
            || baseline.is_some_and(|prediction| prediction.output == output.name)
        {
            return None;
        }

        // Use the median of the three labels as a coarse destination on the monitor.
        let median = |coordinate: fn(&Example) -> f64| {
            let mut values: [f64; MIN_EXAMPLES] =
                std::array::from_fn(|i| coordinate(supporters[i].0));
            values.sort_unstable_by(f64::total_cmp);
            values[MIN_EXAMPLES / 2]
        };
        let point = (
            median(|example| example.target.0),
            median(|example| example.target.1),
        );
        Some(Prediction {
            output: output.at(point)?,
            point,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gaze::{Profile, Target as CalibrationTarget};

    #[test]
    fn correction_requires_repeated_labels_and_stays_local_to_the_pose() {
        let outputs: Vec<_> = (0..2)
            .map(|index| Output {
                name: index.to_string(),
                x: 0.0,
                y: f64::from(index) * 1000.0,
                width: 1000.0,
                height: 1000.0,
            })
            .collect();
        let observations = |(x, y): (f64, f64), head_x| Observation {
            face_size: 0.25,
            feature: [0.0, 0.0, 0.0, 0.0, head_x, 0.55, x / 1000.0, y / 2000.0],
        };
        let targets: Vec<_> = outputs
            .iter()
            .enumerate()
            .flat_map(|(index, output)| {
                [(0.2, 0.2), (0.8, 0.2), (0.5, 0.5), (0.2, 0.8), (0.8, 0.8)]
                    .into_iter()
                    .map(move |position| CalibrationTarget {
                        output: index,
                        position,
                        frames: vec![observations(output.point(position), 0.5).feature; 14],
                    })
            })
            .collect();
        let model = Calibration::Legacy(Box::new(
            Profile::fit("/dev/video0", outputs.clone(), &targets).unwrap(),
        ));
        let pose = observations((500.0, 500.0), 0.5);
        let baseline = model.predict(&pose).unwrap();
        let example = |x, y, output: &str, pose: Observation| Report {
            version: 1,
            outputs: outputs.clone(),
            target: Target {
                output: output.into(),
                x,
                y,
            },
            sample: Some(Sample {
                observation: Some(pose),
                projected: model.estimate(&pose),
            }),
        };
        let mut learned = Corrections::default();
        for x in [200.0, 500.0] {
            learned.add(&model, &outputs, example(x, 1500.0, "1", pose));
        }
        assert!(
            learned
                .apply(&model, &pose, Some(baseline), &outputs)
                .is_none()
        );
        learned.add(&model, &outputs, example(800.0, 1500.0, "1", pose));
        let prediction = learned
            .apply(&model, &pose, Some(baseline), &outputs)
            .unwrap();
        assert_eq!(
            (prediction.output, prediction.point),
            ("1", (500.0, 1500.0))
        );

        let displaced = observations((500.0, 500.0), 0.56);
        assert!(
            learned
                .apply(&model, &displaced, Some(baseline), &outputs)
                .is_none()
        );
        assert_eq!(
            learned.apply(&model, &pose, None, &outputs).unwrap().output,
            "1"
        );
        let opposing_pose = observations((515.0, 500.0), 0.5);
        learned.add(&model, &outputs, example(500.0, 500.0, "0", opposing_pose));
        assert!(
            learned
                .apply(&model, &opposing_pose, Some(baseline), &outputs)
                .is_none()
        );
    }
}
