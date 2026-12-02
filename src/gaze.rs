use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::language::{tr, tr_format};

pub const FEATURES: usize = 8;
pub type Feature = [f64; FEATURES];
pub const HEAD_X: usize = 4;
const HEAD_POSITION: std::ops::Range<usize> = HEAD_X..6;
const MIN_SIZE_CHANGE: f64 = 0.10;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Observation {
    pub feature: Feature,
    pub face_size: f64,
}

impl Observation {
    pub fn head_y(&self) -> f64 {
        self.feature[HEAD_POSITION.end - 1]
    }
}

#[derive(Clone, Copy)]
pub struct Prediction<'a> {
    pub output: &'a str,
    pub point: (f64, f64),
}
const COEFFICIENTS: usize = FEATURES + 1;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Output {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Output {
    pub fn at(&self, (x, y): (f64, f64)) -> Option<&str> {
        (x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height)
            .then_some(self.name.as_str())
    }

    pub fn point(&self, fraction: (f64, f64)) -> (f64, f64) {
        (
            self.x + self.width * fraction.0,
            self.y + self.height * fraction.1,
        )
    }
}

pub fn layout(json: &str) -> Result<Vec<Output>> {
    let mut outputs: Vec<Output> = serde_json::from_str(json)?;
    outputs.sort_by(|left, right| left.name.cmp(&right.name));
    ensure!(
        outputs.len() >= 2
            && outputs.iter().all(|output| {
                !output.name.is_empty()
                    && [output.x, output.y, output.width, output.height]
                        .iter()
                        .all(|v| v.is_finite())
                    && output.width > 0.0
                    && output.height > 0.0
            })
            && outputs.windows(2).all(|pair| pair[0].name != pair[1].name),
        tr!(
            "At least two separate monitors are required",
            "Потрібні щонайменше два окремі монітори"
        )
    );
    Ok(outputs)
}

#[derive(Debug)]
pub struct Target {
    pub output: usize,
    pub position: (f64, f64),
    pub frames: Vec<Feature>,
}

#[derive(Deserialize, Serialize)]
pub struct Profile {
    version: u32,
    camera: String,
    pub outputs: Vec<Output>,
    mean: Feature,
    scale: Feature,
    horizontal: [f64; COEFFICIENTS],
    vertical: [f64; COEFFICIENTS],
    centers: Vec<Feature>,
    max_distance: f64,
    origin: (f64, f64),
    span: (f64, f64),
}

fn standardized(feature: &Feature, mean: &Feature, scale: &Feature) -> Feature {
    std::array::from_fn(|i| (feature[i] - mean[i]) / scale[i])
}

fn vector(feature: &Feature) -> [f64; COEFFICIENTS] {
    std::array::from_fn(|i| if i == FEATURES { 1.0 } else { feature[i] })
}

fn distance(left: &Feature, right: &Feature) -> f64 {
    left.iter()
        .zip(right)
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f64>()
        .sqrt()
}

fn dot(left: &[f64; COEFFICIENTS], right: &[f64; COEFFICIENTS]) -> f64 {
    left.iter().zip(right).map(|(a, b)| a * b).sum()
}

impl Profile {
    pub fn fit(camera: &str, outputs: Vec<Output>, targets: &[Target]) -> Result<Self> {
        let training: Vec<_> = targets.iter().collect();
        let model = Self::fit_model(camera, outputs, &training)?;
        for (i, output) in model.outputs.iter().enumerate() {
            let validation = targets
                .iter()
                .filter(|target| target.output == i)
                .flat_map(|target| target.frames.iter().skip(1).step_by(2));
            let total = validation.clone().count();
            let correct = validation
                .filter(|f| {
                    model
                        .predict(f)
                        .is_some_and(|prediction| prediction.output == output.name)
                })
                .count();
            ensure!(
                total > 0 && correct * 5 >= total * 4,
                tr_format!(
                    "Calibration for {} recognized {correct}/{total} frames. Try again in better lighting and look directly at the dots.",
                    "Калібрування {} розпізнало {correct}/{total} кадрів. Повтори при кращому освітленні та дивись прямо на точки.",
                    output.name,
                )
            );
        }
        Ok(model)
    }

    fn fit_model(camera: &str, outputs: Vec<Output>, targets: &[&Target]) -> Result<Self> {
        let training = targets.iter().flat_map(|target| {
            target
                .frames
                .iter()
                .step_by(2)
                .map(move |feature| (target, feature))
        });
        let count = training.clone().count() as f64;
        ensure!(
            count > COEFFICIENTS as f64,
            tr!(
                "Too few frames for calibration",
                "Замало кадрів для калібрування"
            )
        );
        let mean =
            std::array::from_fn(|i| training.clone().map(|(_, f)| f[i]).sum::<f64>() / count);
        let scale = std::array::from_fn(|i| {
            let variance = training
                .clone()
                .map(|(_, f)| (f[i] - mean[i]).powi(2))
                .sum::<f64>();
            (variance / count).sqrt().max(0.012)
        });
        let origin = (
            outputs.iter().map(|out| out.x).reduce(f64::min).unwrap(),
            outputs.iter().map(|out| out.y).reduce(f64::min).unwrap(),
        );
        let span = (
            outputs
                .iter()
                .map(|out| out.x + out.width)
                .reduce(f64::max)
                .unwrap()
                - origin.0,
            outputs
                .iter()
                .map(|out| out.y + out.height)
                .reduce(f64::max)
                .unwrap()
                - origin.1,
        );
        let mut covariance = [[0.0; COEFFICIENTS]; COEFFICIENTS];
        let mut horizontal = [0.0; COEFFICIENTS];
        let mut vertical = [0.0; COEFFICIENTS];
        for (target, feature) in training {
            let row = vector(&standardized(feature, &mean, &scale));
            let (x, y) = outputs[target.output].point(target.position);
            for i in 0..COEFFICIENTS {
                horizontal[i] += row[i] * (x - origin.0) / span.0;
                vertical[i] += row[i] * (y - origin.1) / span.1;
                for (j, value) in row.iter().enumerate() {
                    covariance[i][j] += row[i] * value;
                }
            }
        }
        for (i, row) in covariance.iter_mut().enumerate().take(FEATURES) {
            row[i] += count * 0.008;
        }
        let centers: Vec<_> = targets
            .iter()
            .map(|target| {
                let mean_feature = std::array::from_fn(|i| {
                    target.frames.iter().step_by(2).map(|f| f[i]).sum::<f64>()
                        / target.frames.len().div_ceil(2) as f64
                });
                standardized(&mean_feature, &mean, &scale)
            })
            .collect();
        let variation = targets
            .iter()
            .zip(&centers)
            .flat_map(|(target, center)| {
                target
                    .frames
                    .iter()
                    .map(|feature| distance(&standardized(feature, &mean, &scale), center))
            })
            .reduce(f64::max)
            .unwrap_or(0.0);
        Ok(Self {
            version: 1,
            camera: camera.into(),
            outputs,
            mean,
            scale,
            horizontal: solve(covariance, horizontal)?,
            vertical: solve(covariance, vertical)?,
            centers,
            max_distance: (variation + 1.1).clamp(2.25, 4.25),
            origin,
            span,
        })
    }

    pub fn matches(&self, camera: &str, outputs: &[Output]) -> bool {
        self.version == 1 && self.camera == camera && self.outputs == outputs
    }

    fn predict(&self, feature: &Feature) -> Option<Prediction<'_>> {
        locate(&self.outputs, self.estimate(feature)?)
    }

    fn estimate(&self, feature: &Feature) -> Option<(f64, f64)> {
        let standardized = standardized(feature, &self.mean, &self.scale);
        if !self
            .centers
            .iter()
            .any(|center| distance(&standardized, center) <= self.max_distance)
        {
            return None;
        }
        let values = vector(&standardized);
        Some((
            self.origin.0 + self.span.0 * dot(&values, &self.horizontal),
            self.origin.1 + self.span.1 * dot(&values, &self.vertical),
        ))
    }
}

pub(crate) fn locate(outputs: &[Output], point: (f64, f64)) -> Option<Prediction<'_>> {
    let mut matching = outputs.iter().filter_map(|output| output.at(point));
    let output = matching.next()?;
    matching
        .next()
        .is_none()
        .then_some(Prediction { output, point })
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub enum Calibration {
    Multiple(Box<DistanceCalibration>),
    Legacy(Box<Profile>),
}

#[derive(Deserialize, Serialize)]
pub struct DistanceCalibration {
    version: u32,
    // Ordered from largest to smallest apparent face size.
    profiles: [DistanceProfile; 3],
}

#[derive(Deserialize, Serialize)]
pub struct DistanceProfile {
    face_size: f64,
    model: Profile,
}

#[derive(Serialize)]
pub struct CalibrationQuality {
    pub camera_frames: usize,
    pub eye_detections: usize,
    pub projections: usize,
    pub in_layout: usize,
    pub mean_absolute_x_px: Option<f64>,
    pub mean_absolute_y_px: Option<f64>,
}

impl DistanceProfile {
    pub fn fit(
        camera: &str,
        outputs: Vec<Output>,
        targets: &[Target],
        mut sizes: Vec<f64>,
        previous: Option<&Self>,
    ) -> Result<Self> {
        sizes.sort_unstable_by(f64::total_cmp);
        let face_size = *sizes
            .get(sizes.len() / 2)
            .filter(|size| size.is_finite() && **size > 0.0)
            .ok_or_else(|| {
                anyhow::anyhow!(tr!(
                    "Could not estimate face size",
                    "Не вдалося оцінити розмір обличчя"
                ))
            })?;
        if let Some(previous) = previous {
            ensure!(
                face_size <= previous.face_size * (1.0 - MIN_SIZE_CHANGE),
                tr!(
                    "This distance is too close to the previous one. Move farther back and repeat this pass.",
                    "Ця відстань надто схожа на попередню. Відсунься далі й повтори цей прохід."
                )
            );
        }
        let model = Profile::fit(camera, outputs, targets)?;
        Ok(Self { face_size, model })
    }

    pub fn quality(&self, targets: &[Target], camera_frames: usize) -> Result<CalibrationQuality> {
        let outputs = &self.model.outputs;
        let mut points = 0;
        let mut in_layout = 0;
        let mut x_error = 0.0;
        let mut y_error = 0.0;
        for target in targets {
            // Hold out the screen location in every head position.
            let training: Vec<_> = targets
                .iter()
                .filter(|other| other.output != target.output || other.position != target.position)
                .collect();
            let fold = Profile::fit_model(&self.model.camera, outputs.clone(), &training)?;
            let (x, y) = outputs[target.output].point(target.position);
            for feature in &target.frames {
                if let Some(estimate) = fold.estimate(feature) {
                    x_error += (estimate.0 - x).abs();
                    y_error += (estimate.1 - y).abs();
                    points += 1;
                    in_layout += usize::from(locate(outputs, estimate).is_some());
                }
            }
        }
        Ok(CalibrationQuality {
            camera_frames,
            eye_detections: targets.iter().map(|target| target.frames.len()).sum(),
            projections: points,
            in_layout,
            mean_absolute_x_px: (points > 0).then(|| x_error / points as f64),
            mean_absolute_y_px: (points > 0).then(|| y_error / points as f64),
        })
    }
}

impl Calibration {
    pub fn with_distances(profiles: [DistanceProfile; 3]) -> Self {
        Self::Multiple(Box::new(DistanceCalibration {
            version: 2,
            profiles,
        }))
    }

    pub fn matches(&self, camera: &str, outputs: &[Output]) -> bool {
        match self {
            Self::Legacy(profile) => profile.matches(camera, outputs),
            Self::Multiple(calibration) => {
                calibration.version == 2
                    && calibration.profiles.iter().all(|profile| {
                        profile.face_size.is_finite()
                            && profile.face_size > 0.0
                            && profile.model.matches(camera, outputs)
                    })
                    && calibration
                        .profiles
                        .windows(2)
                        .all(|pair| pair[0].face_size > pair[1].face_size)
            }
        }
    }

    pub fn predict(&self, observation: &Observation) -> Option<Prediction<'_>> {
        let outputs = match self {
            Self::Legacy(profile) => &profile.outputs,
            Self::Multiple(calibration) => &calibration.profiles[0].model.outputs,
        };
        locate(outputs, self.estimate(observation)?)
    }

    pub fn feature_distance(&self, a: &Observation, b: &Observation) -> f64 {
        let scale = match self {
            Self::Legacy(profile) => &profile.scale,
            Self::Multiple(calibration) => {
                &calibration
                    .profiles
                    .iter()
                    .min_by(|left, right| {
                        (left.face_size - a.face_size)
                            .abs()
                            .total_cmp(&(right.face_size - a.face_size).abs())
                    })
                    .expect("distance calibration has three profiles")
                    .model
                    .scale
            }
        };
        a.feature
            .iter()
            .zip(b.feature)
            .zip(scale)
            .map(|((left, right), scale)| ((left - right) / scale).powi(2))
            .sum::<f64>()
            .sqrt()
    }

    pub fn estimate(&self, observation: &Observation) -> Option<(f64, f64)> {
        match self {
            Self::Legacy(profile) => profile.estimate(&observation.feature),
            Self::Multiple(calibration) => calibration.estimate(observation),
        }
    }
}

impl DistanceCalibration {
    fn estimate(&self, observation: &Observation) -> Option<(f64, f64)> {
        let [near, middle, far] = &self.profiles;
        let size = observation.face_size;
        // Reuse the far model a little beyond its anchor, with its feature checks still applied.
        if !size.is_finite() || size > near.face_size * 1.2 || size < far.face_size * 0.72 {
            return None;
        }
        if size >= near.face_size {
            return near.model.estimate(&observation.feature);
        }
        if size <= far.face_size {
            return far.model.estimate(&observation.feature);
        }
        if size == middle.face_size {
            return middle.model.estimate(&observation.feature);
        }

        let (large, small) = if size > middle.face_size {
            (near, middle)
        } else {
            (middle, far)
        };
        let weight = (large.face_size - size) / (large.face_size - small.face_size);
        let blend = |a: f64, b: f64| a + weight * (b - a);
        let estimate = |profile: &Profile| {
            let mut feature = observation.feature;
            // Preserve how far the eyes moved from their expected height and horizontal
            // position, while evaluating each model in its own calibrated camera pose.
            for i in HEAD_POSITION {
                let expected = blend(large.model.mean[i], small.model.mean[i]);
                feature[i] += profile.mean[i] - expected;
            }
            profile.estimate(&feature)
        };
        match (estimate(&large.model), estimate(&small.model)) {
            (Some(a), Some(b)) => Some((blend(a.0, b.0), blend(a.1, b.1))),
            (a, b) => a.or(b),
        }
    }
}

fn solve(
    mut matrix: [[f64; COEFFICIENTS]; COEFFICIENTS],
    mut values: [f64; COEFFICIENTS],
) -> Result<[f64; COEFFICIENTS]> {
    for column in 0..COEFFICIENTS {
        let pivot = (column..COEFFICIENTS)
            .max_by(|a, b| {
                matrix[*a][column]
                    .abs()
                    .total_cmp(&matrix[*b][column].abs())
            })
            .unwrap();
        matrix.swap(column, pivot);
        values.swap(column, pivot);
        let divisor = matrix[column][column];
        ensure!(
            divisor.abs() > 1e-9,
            tr!(
                "Gaze directions are too similar",
                "Недостатнє розділення напрямків погляду"
            )
        );
        for value in &mut matrix[column][column..] {
            *value /= divisor;
        }
        values[column] /= divisor;
        for row in 0..COEFFICIENTS {
            if row != column {
                let factor = matrix[row][column];
                for index in column..COEFFICIENTS {
                    matrix[row][index] -= factor * matrix[column][index];
                }
                values[row] -= factor * values[column];
            }
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stacked_screens_and_off_screen_gaze() {
        let outputs: Vec<_> = (0..2)
            .map(|i| Output {
                name: i.to_string(),
                x: 0.0,
                y: 1080.0 * i as f64,
                width: 1920.0,
                height: 1080.0,
            })
            .collect();
        let feature = |(x, y): (f64, f64)| {
            [
                x / 1920.0,
                y / 2160.0,
                x / 3840.0,
                y / 4320.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ]
        };
        let mut targets = Vec::new();
        for (index, output) in outputs.iter().enumerate() {
            for (x, y) in [(0.2, 0.2), (0.8, 0.2), (0.5, 0.5), (0.2, 0.8), (0.8, 0.8)] {
                targets.push(Target {
                    output: index,
                    position: (x, y),
                    frames: vec![feature(output.point((x, y))); 14],
                });
            }
        }
        let model = Profile::fit("/dev/video0", outputs, &targets).unwrap();
        let left = model.predict(&feature((450.0, 540.0))).unwrap();
        let right = model.predict(&feature((1500.0, 540.0))).unwrap();
        assert_eq!(left.output, "0");
        assert_eq!(right.output, "0");
        assert!(left.point.0 < 960.0 && right.point.0 > 960.0);
        assert_eq!(
            model
                .predict(&feature((960.0, 1620.0)))
                .map(|prediction| prediction.output),
            Some("1")
        );
        assert!(model.predict(&feature((960.0, 2500.0))).is_none());
        assert!(
            model
                .predict(&[0.0, 0.0, 0.0, 0.0, 10.0, 0.0, 0.0, 0.0])
                .is_none()
        );
    }

    #[test]
    fn lateral_samples_allow_gaze_predictions_off_center() {
        let outputs: Vec<_> = (0..2)
            .map(|index| Output {
                name: index.to_string(),
                x: 0.0,
                y: 1080.0 * f64::from(index),
                width: 1920.0,
                height: 1080.0,
            })
            .collect();
        let feature = |(x, y): (f64, f64), head_x: f64| {
            let mut feature = [0.0; FEATURES];
            feature[HEAD_X] = head_x;
            feature[6] = x / 1920.0 + 2.0 * (head_x - 0.5);
            feature[7] = y / 2160.0;
            feature
        };
        let mut targets = Vec::new();
        for (index, output) in outputs.iter().enumerate() {
            for position in [(0.2, 0.2), (0.8, 0.2), (0.5, 0.5), (0.2, 0.8), (0.8, 0.8)] {
                targets.push(Target {
                    output: index,
                    position,
                    frames: vec![feature(output.point(position), 0.5); 14],
                });
            }
        }
        let centered = Profile::fit("/dev/video0", outputs.clone(), &targets).unwrap();
        for head_x in [0.4, 0.6] {
            let position = (0.5, 0.5);
            targets.push(Target {
                output: 1,
                position,
                frames: vec![feature(outputs[1].point(position), head_x); 14],
            });
        }
        let calibrated = Profile::fit("/dev/video0", outputs.clone(), &targets).unwrap();

        for head_x in [0.42, 0.58] {
            for x_fraction in [0.30, 0.70] {
                let point = outputs[1].point((x_fraction, 0.55));
                let shifted = feature(point, head_x);
                assert!(centered.predict(&shifted).is_none());
                let prediction = calibrated.predict(&shifted).unwrap();
                assert_eq!(prediction.output, "1");
                assert!((prediction.point.0 - point.0).abs() < 50.0);
            }
        }
    }

    #[test]
    fn distance_calibration_interpolates_after_recentering_head_height() {
        let outputs: Vec<_> = (0..2)
            .map(|i| Output {
                name: i.to_string(),
                x: 0.0,
                y: 1000.0 * f64::from(i),
                width: 1000.0,
                height: 1000.0,
            })
            .collect();
        let feature = |(x, y): (f64, f64), height: f64, bias: f64| {
            [
                x / 1000.0,
                y / 2000.0 + bias,
                0.0,
                0.0,
                0.50,
                height,
                0.0,
                0.0,
            ]
        };
        let targets_at = |height, bias| {
            let mut targets = Vec::new();
            for (index, output) in outputs.iter().enumerate() {
                for position in [(0.2, 0.2), (0.8, 0.2), (0.5, 0.5), (0.2, 0.8), (0.8, 0.8)] {
                    targets.push(Target {
                        output: index,
                        position,
                        frames: vec![feature(output.point(position), height, bias); 14],
                    });
                }
            }
            targets
        };

        let train = |size, height, bias, previous| {
            DistanceProfile::fit(
                "/dev/video0",
                outputs.clone(),
                &targets_at(height, bias),
                vec![size; 140],
                previous,
            )
        };
        let near = train(0.4, 0.3, 0.10, None).unwrap();
        let mut held_out = targets_at(0.3, 0.10);
        let quality = near.quality(&held_out, 150).unwrap();
        assert_eq!(quality.camera_frames, 150);
        assert_eq!(quality.eye_detections, 140);
        assert!(quality.projections > 0);
        assert!(quality.mean_absolute_x_px.unwrap() < 10.0);
        assert!(quality.mean_absolute_y_px.unwrap() < 10.0);
        for feature in &mut held_out[0].frames {
            feature[7] = 80.0;
        }
        let quality = near.quality(&held_out, 150).unwrap();
        assert!(quality.projections <= 126);
        assert!(train(0.39, 0.60, 0.0, Some(&near)).is_err());
        let middle = train(0.3, 0.5, 0.0, Some(&near)).unwrap();
        let far = train(0.2, 0.7, -0.10, Some(&middle)).unwrap();
        let observation = Observation {
            feature: feature((500.0, 500.0), 0.4, 0.05),
            face_size: 0.35,
        };
        assert!(near.model.predict(&observation.feature).is_none());
        assert!(middle.model.predict(&observation.feature).is_none());

        let model = Calibration::with_distances([near, middle, far]);
        let reloaded: Calibration =
            serde_json::from_str(&serde_json::to_string(&model).unwrap()).unwrap();
        assert!(reloaded.matches("/dev/video0", &outputs));
        let upper = reloaded.predict(&observation).unwrap();
        assert_eq!(upper.output, "0");
        assert!((upper.point.1 - 500.0).abs() < 10.0);
        let lower = reloaded
            .predict(&Observation {
                feature: feature((500.0, 1500.0), 0.6, -0.05),
                face_size: 0.25,
            })
            .unwrap();
        assert_eq!(lower.output, "1");
        assert!((lower.point.1 - 1500.0).abs() < 10.0);
        let past_far = Observation {
            feature: feature((500.0, 1500.0), 0.7, -0.10),
            face_size: 0.15,
        };
        assert_eq!(reloaded.predict(&past_far).unwrap().output, "1");
        assert!(
            reloaded
                .predict(&Observation {
                    face_size: 0.1,
                    ..observation
                })
                .is_none()
        );

        let legacy = Profile::fit("/dev/video0", outputs.clone(), &targets_at(0.5, 0.0)).unwrap();
        let reloaded: Calibration =
            serde_json::from_str(&serde_json::to_string(&legacy).unwrap()).unwrap();
        assert!(reloaded.matches("/dev/video0", &outputs));
        let hit = reloaded
            .predict(&Observation {
                feature: feature((500.0, 500.0), 0.5, 0.0),
                face_size: 0.0,
            })
            .unwrap();
        assert_eq!(hit.output, "0");
    }
}
