use crate::capture::CaptureError;

const GRID: usize = 32;
const SAMPLES: usize = GRID * GRID;
// Camera poses can share most of the image; reject noise without requiring a new scene.
const MEAN_CHANGE: u64 = 3;
const PIXEL_CHANGE: u64 = 8;

pub struct CutDetector {
    previous: [[u8; 3]; SAMPLES],
    dimensions: Option<(u32, u32)>,
}

impl Default for CutDetector {
    fn default() -> Self {
        Self {
            previous: [[0; 3]; SAMPLES],
            dimensions: None,
        }
    }
}

impl CutDetector {
    /// The first frame starts the initial shot; later shots require a visual cut.
    /// Alpha and row padding are ignored. A resize only establishes a new baseline.
    pub fn observe(
        &mut self,
        width: u32,
        height: u32,
        format: u32,
        pixels: &[u8],
    ) -> Result<bool, CaptureError> {
        let channels = match format {
            28 => [0, 1, 2], // DXGI_FORMAT_R8G8B8A8_UNORM
            87 => [2, 1, 0], // DXGI_FORMAT_B8G8R8A8_UNORM
            _ => return Err(CaptureError::UnsupportedFormat(format)),
        };
        if width == 0 || height == 0 {
            return Err(CaptureError::D3d(
                "Spout frame has no dimensions".to_owned(),
            ));
        }
        let row_pitch = pixels.len() / height as usize;
        if row_pitch < width as usize * 4 || !pixels.len().is_multiple_of(height as usize) {
            return Err(CaptureError::D3d(
                "Spout staging texture has an invalid row pitch".to_owned(),
            ));
        }
        let initial_shot = self.dimensions.is_none();
        let comparable = self.dimensions == Some((width, height));
        let mut total = 0u64;
        let mut changed = 0;
        for y in 0..GRID {
            let row = ((2 * y + 1) * height as usize / (2 * GRID)) * row_pitch;
            for x in 0..GRID {
                let offset = row + ((2 * x + 1) * width as usize / (2 * GRID)) * 4;
                let current = channels.map(|channel| pixels[offset + channel]);
                let previous = &mut self.previous[y * GRID + x];
                let difference: u64 = current
                    .iter()
                    .zip(previous.iter())
                    .map(|(a, b)| a.abs_diff(*b) as u64)
                    .sum();
                total += difference;
                changed += usize::from(difference >= PIXEL_CHANGE * 3);
                *previous = current;
            }
        }
        self.dimensions = Some((width, height));
        let cut = initial_shot
            || (comparable && total >= MEAN_CHANGE * 3 * SAMPLES as u64 && changed * 10 >= SAMPLES);
        if total != 0 || initial_shot {
            log::debug!(
                "Spout cut check: {width}x{height}, initial={initial_shot}, comparable={comparable}, mean_change={:.2}/255, changed={changed}/{SAMPLES}, cut={cut}",
                total as f64 / (3 * SAMPLES) as f64,
            );
        }
        Ok(cut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(value: u8) -> Vec<u8> {
        [value, value, value, 255].repeat(SAMPLES)
    }

    #[test]
    fn returns_initial_shot_then_waits_for_a_new_cut() {
        let mut detector = CutDetector::default();
        assert!(detector.observe(32, 32, 28, &frame(10)).unwrap());
        assert!(!detector.observe(32, 32, 28, &frame(12)).unwrap());
        assert!(detector.observe(32, 32, 28, &frame(180)).unwrap());
        assert!(!detector.observe(32, 32, 28, &frame(180)).unwrap());
    }

    #[test]
    fn detects_a_camera_move_with_partially_overlapping_views() {
        let mut detector = CutDetector::default();
        detector.observe(32, 32, 28, &frame(40)).unwrap();
        let mut moved = frame(40);
        for pixel in moved.as_chunks_mut::<4>().0.iter_mut().take(SAMPLES / 4) {
            pixel[..3].fill(56);
        }
        assert!(detector.observe(32, 32, 28, &moved).unwrap());
        assert!(!detector.observe(32, 32, 28, &moved).unwrap());
    }

    #[test]
    fn rejects_small_local_motion_and_minor_frame_noise() {
        let mut detector = CutDetector::default();
        detector.observe(32, 32, 28, &frame(0)).unwrap();
        let mut moving_object = frame(0);
        moving_object[..40].fill(255);
        assert!(!detector.observe(32, 32, 28, &moving_object).unwrap());
        detector.observe(32, 32, 28, &frame(0)).unwrap();
        assert!(!detector.observe(32, 32, 28, &frame(2)).unwrap());
    }

    #[test]
    fn ignores_alpha_padding_and_channel_order() {
        let mut detector = CutDetector::default();
        let rgba = [200, 50, 10, 255].repeat(SAMPLES);
        detector.observe(32, 32, 28, &rgba).unwrap();
        let mut bgra = Vec::new();
        for _ in 0..32 {
            bgra.extend([10, 50, 200, 0].repeat(32));
            bgra.extend([255; 16]);
        }
        assert!(!detector.observe(32, 32, 87, &bgra).unwrap());
    }

    #[test]
    fn resize_rebaselines_then_detects_next_cut() {
        let mut detector = CutDetector::default();
        detector.observe(32, 32, 28, &frame(0)).unwrap();
        assert!(!detector.observe(1, 1, 28, &[255; 4]).unwrap());
        assert!(detector.observe(1, 1, 28, &[0; 4]).unwrap());
    }

    #[test]
    fn rejects_unsupported_or_malformed_frames() {
        let mut detector = CutDetector::default();
        assert!(matches!(
            detector.observe(1, 1, 99, &[0; 4]),
            Err(CaptureError::UnsupportedFormat(99))
        ));
        assert!(detector.observe(0, 1, 28, &[]).is_err());
        assert!(detector.observe(32, 32, 28, &[0; 4]).is_err());
    }
}
