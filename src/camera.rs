use anyhow::{Context, Result, ensure};
use opencv::{
    core::{self, Mat, Ptr, Size, Vector},
    imgcodecs, imgproc,
    objdetect::FaceDetectorYN,
    prelude::*,
    videoio::{self, VideoCapture},
};

use crate::language::{tr, tr_format};

use crate::gaze::Observation;

pub struct Detector {
    detector: Ptr<FaceDetectorYN>,
    small: Mat,
    faces: Mat,
    gray: Mat,
}

impl Detector {
    pub fn new() -> Result<Self> {
        core::set_num_threads(2)?;
        let model = Vector::from_slice(include_bytes!("../assets/yunet.onnx"));
        let detector = FaceDetectorYN::create_1(
            "onnx",
            &model,
            &Vector::new(),
            Size::new(320, 320),
            0.85,
            0.3,
            100,
            0,
            0,
        )?;
        Ok(Self {
            detector,
            small: Mat::default(),
            faces: Mat::default(),
            gray: Mat::default(),
        })
    }

    pub fn measure(&mut self, frame: &Mat) -> Result<Option<Observation>> {
        const STANDARD_WIDTH: i32 = 320;
        const DISTANT_WIDTH: i32 = 640;
        const SMALL_FACE: f64 = 0.20;
        let standard = self.measure_at_width(frame, STANDARD_WIDTH)?;
        let distant_width = frame.cols().min(DISTANT_WIDTH);
        if self.faces.rows() > 1
            || distant_width <= STANDARD_WIDTH
            || standard
                .as_ref()
                .is_some_and(|gaze| gaze.face_size >= SMALL_FACE)
        {
            return Ok(standard);
        }

        let detailed = self.measure_at_width(frame, distant_width)?;
        if self.faces.rows() > 1 {
            return Ok(None);
        }
        Ok(detailed.or(standard))
    }

    fn measure_at_width(&mut self, frame: &Mat, input_width: i32) -> Result<Option<Observation>> {
        let input_height = (frame.rows() * input_width / frame.cols()).max(1);
        let input = Size::new(input_width, input_height);
        imgproc::resize(frame, &mut self.small, input, 0.0, 0.0, imgproc::INTER_AREA)?;
        self.detector.set_input_size(input)?;
        self.detector.detect(&self.small, &mut self.faces)?;
        if self.faces.rows() != 1 {
            return Ok(None);
        }
        let scale = [
            frame.cols() as f64 / input_width as f64,
            frame.rows() as f64 / input_height as f64,
        ];
        let values = self.faces.data_typed::<f32>()?;
        let face_size = ((f64::from(values[2]) / f64::from(input_width))
            * (f64::from(values[3]) / f64::from(input_height)))
        .sqrt();
        if !face_size.is_finite() || face_size <= 0.0 {
            return Ok(None);
        }
        let point = |i| [values[i] as f64 * scale[0], values[i + 1] as f64 * scale[1]];
        let first = point(4);
        let second = point(6);
        let (left, right) = if first[0] < second[0] {
            (first, second)
        } else {
            (second, first)
        };
        let nose = point(8);
        let mouth = mid(point(10), point(12));
        let center = mid(left, right);
        let eye_distance = (right[0] - left[0]).hypot(right[1] - left[1]);
        if eye_distance < 23.0 || (right[0] - left[0]) < 0.75 * eye_distance {
            return Ok(None);
        }

        imgproc::cvt_color_def(frame, &mut self.gray, imgproc::COLOR_BGR2GRAY)?;
        let Some(left_pupil) = pupil(&self.gray, left, eye_distance)? else {
            return Ok(None);
        };
        let Some(right_pupil) = pupil(&self.gray, right, eye_distance)? else {
            return Ok(None);
        };
        let iris = mid(left_pupil, right_pupil);

        let head_x = center[0] / f64::from(frame.cols());
        let head_y = center[1] / f64::from(frame.rows());

        Ok(Some(Observation {
            face_size,
            feature: [
                (nose[0] - center[0]) / eye_distance,
                (nose[1] - center[1]) / eye_distance,
                (mouth[1] - nose[1]) / eye_distance,
                (right[1] - left[1]) / eye_distance,
                head_x,
                head_y,
                (iris[0] - center[0]) / eye_distance,
                (iris[1] - center[1]) / eye_distance,
            ],
        }))
    }
}

fn mid(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]
}

// Estimate the iris center from the dark pixels in the eye landmark's small
// elliptical neighborhood. The head landmarks still contribute independently.
fn pupil(gray: &Mat, eye: [f64; 2], distance: f64) -> Result<Option<[f64; 2]>> {
    let radius = [distance * 0.20, distance * 0.125];
    let left = (eye[0] - radius[0]).floor() as i32;
    let top = (eye[1] - radius[1]).floor() as i32;
    let right = (eye[0] + radius[0]).ceil() as i32;
    let bottom = (eye[1] + radius[1]).ceil() as i32;
    if left < 0 || top < 0 || right >= gray.cols() || bottom >= gray.rows() {
        return Ok(None);
    }

    let mut levels = [0_usize; 256];
    let mut count = 0;
    let mut pixels = Vec::new();
    for y in top..=bottom {
        for x in left..=right {
            let square = ((x as f64 - eye[0]) / radius[0]).powi(2)
                + ((y as f64 - eye[1]) / radius[1]).powi(2);
            if square <= 1.0 {
                let level = *gray.at_2d::<u8>(y, x)? as usize;
                levels[level] += 1;
                count += 1;
                pixels.push((x as f64, y as f64, level, square));
            }
        }
    }
    let percentile = |rank: usize| {
        let mut cumulative = 0;
        levels
            .iter()
            .position(|frequency| {
                cumulative += frequency;
                cumulative > rank
            })
            .unwrap_or(255)
    };
    let cut = percentile(count / 3);
    if count < 20 || percentile(count * 3 / 4).saturating_sub(cut) < 8 {
        return Ok(None);
    }

    let mut weight_sum = 0.0;
    let mut center = [0.0, 0.0];
    for (x, y, level, square) in pixels {
        let weight = cut.saturating_add(1).saturating_sub(level) as f64 * (1.0 - 0.75 * square);
        weight_sum += weight;
        center[0] += x * weight;
        center[1] += y * weight;
    }
    Ok((weight_sum > 0.0).then(|| [center[0] / weight_sum, center[1] / weight_sum]))
}

pub struct PreviewFrame {
    pub width: i32,
    pub height: i32,
    pub bgr: Vec<u8>,
}

impl PreviewFrame {
    fn from_bgr(frame: &Mat) -> Result<Self> {
        let width = frame.cols().min(240);
        let height = (frame.rows() * width / frame.cols()).max(1);
        let mut preview = Mat::default();
        imgproc::resize(
            frame,
            &mut preview,
            Size::new(width, height),
            0.0,
            0.0,
            imgproc::INTER_AREA,
        )?;
        Ok(Self {
            width,
            height,
            bgr: preview.data_bytes()?.to_vec(),
        })
    }
}

pub struct Camera {
    capture: VideoCapture,
    frame: Mat,
    detector: Detector,
    face_size: Option<f64>,
}

impl Camera {
    pub fn open(path: &str) -> Result<Self> {
        let detector = Detector::new()?;
        let mut capture = VideoCapture::from_file(path, videoio::CAP_V4L2)?;
        ensure!(
            capture.is_opened()?,
            tr_format!(
                "Could not open camera {path}",
                "Не вдалося відкрити камеру {path}"
            )
        );
        capture.set(
            videoio::CAP_PROP_FOURCC,
            videoio::VideoWriter::fourcc('M', 'J', 'P', 'G')? as f64,
        )?;
        capture.set(videoio::CAP_PROP_FRAME_WIDTH, 1280.0)?;
        capture.set(videoio::CAP_PROP_FRAME_HEIGHT, 720.0)?;
        capture.set(videoio::CAP_PROP_FPS, 30.0)?;
        capture.set(videoio::CAP_PROP_BUFFERSIZE, 1.0)?;
        Ok(Self {
            capture,
            detector,
            frame: Mat::default(),
            face_size: None,
        })
    }

    pub fn read(&mut self) -> Result<Option<Observation>> {
        ensure!(
            self.capture.read(&mut self.frame)? && !self.frame.empty(),
            tr!(
                "The camera stopped sending frames",
                "Камера перестала надсилати кадри"
            )
        );
        let mut detection = self.detector.measure(&self.frame)?;
        self.face_size = detection.as_mut().map(|observation| {
            if let Some(previous) = self.face_size {
                observation.face_size = previous + (observation.face_size - previous) * 0.25;
            }
            observation.face_size
        });
        Ok(detection)
    }

    pub fn preview(&self) -> Result<PreviewFrame> {
        PreviewFrame::from_bgr(&self.frame)
    }

    pub fn dimensions(&self) -> (i32, i32) {
        (self.frame.cols(), self.frame.rows())
    }
}

pub fn check_image(path: &str) -> Result<()> {
    let frame = imgcodecs::imread(path, imgcodecs::IMREAD_COLOR)?;
    ensure!(
        !frame.empty(),
        tr!(
            "Could not read the image",
            "Не вдалося прочитати зображення"
        )
    );
    let feature = Detector::new()?
        .measure(&frame)
        .context(tr!("Detection failed", "Помилка розпізнавання"))?;
    ensure!(
        feature.is_some(),
        tr!(
            "Could not detect gaze features from a single face",
            "Не вдалося отримати ознаки погляду від одного обличчя"
        )
    );
    println!(
        "{}",
        tr!("Gaze features detected", "Ознаки погляду розпізнано")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_keeps_the_camera_aspect_ratio_and_bgr_pixels() {
        let frame = Mat::new_rows_cols_with_default(
            720,
            1280,
            core::CV_8UC3,
            core::Scalar::new(20.0, 80.0, 180.0, 0.0),
        )
        .unwrap();
        let preview = PreviewFrame::from_bgr(&frame).unwrap();

        assert_eq!((preview.width, preview.height), (240, 135));
        assert_eq!(preview.bgr.len(), 240 * 135 * 3);
        assert!(
            preview
                .bgr
                .chunks_exact(3)
                .all(|pixel| pixel == [20, 80, 180])
        );
    }
}
