//! Decoded artwork for a square destination. Sizes here are in physical pixels.

const EDGE_STEP: u32 = 32;
const THUMBNAIL: u32 = 96;
pub const MEDIUM: u32 = 320;
const LARGE: u32 = 640;
pub const FALLBACK_BUCKETS: [u32; 3] = [MEDIUM, LARGE, THUMBNAIL];

#[derive(Clone, Copy)]
pub struct CoverSize {
    edge: u32,
    bucket: u32,
}

impl CoverSize {
    /// The old request size identifies the cache entry and its share of the cache.
    pub fn new(edge: u32, old_request: u32) -> Self {
        let bucket = match old_request {
            0..=110 => THUMBNAIL,
            111..=420 => MEDIUM,
            _ => LARGE,
        };
        let edge = edge.checked_next_multiple_of(EDGE_STEP).unwrap_or(u32::MAX);
        Self { edge, bucket }
    }

    pub fn edge(self) -> u32 {
        self.edge
    }

    pub fn bucket(self) -> u32 {
        self.bucket
    }

    pub fn old_source(self) -> u32 {
        self.bucket.max(MEDIUM)
    }

    /// Use the same files when they have enough pixels and ask for larger art when needed.
    pub fn source(self) -> u32 {
        if self.edge > MEDIUM {
            self.edge.checked_next_multiple_of(LARGE).unwrap_or(u32::MAX)
        } else {
            self.old_source()
        }
    }

    /// The allocation the old cache would have charged for this source and bucket.
    pub fn previous_bytes(self, width: u32, height: u32) -> usize {
        let longest = width.max(height);
        if longest > self.bucket + self.bucket / 4 {
            let ratio = f64::from(self.bucket) / f64::from(longest);
            let scaled = |edge| (f64::from(edge) * ratio).round().max(1.0) as usize;
            scaled(width) * scaled(height) * 4
        } else {
            width as usize * height as usize * 4
        }
    }

    /// Keep the short edge big enough to fill the square after the renderer's centre crop.
    pub fn dimensions(self, width: u32, height: u32) -> (u32, u32) {
        let shortest = width.min(height);
        if shortest <= self.edge {
            return (width, height);
        }
        let scale = |side: u32| {
            (u64::from(side) * u64::from(self.edge)).div_ceil(u64::from(shortest)) as u32
        };
        (scale(width), scale(height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grid_uses_enough_physical_pixels_at_each_scale() {
        for (drawing, old_request, supply, decoded) in [
            (192, 200, 320, 192),
            (240, 250, 320, 256),
            (288, 300, 320, 288),
            (384, 400, 640, 384),
        ] {
            let size = CoverSize::new(drawing, old_request);
            assert_eq!(size.bucket(), MEDIUM);
            assert_eq!(size.source(), supply);
            assert_eq!(size.dimensions(supply, supply), (decoded, decoded));
        }
    }

    #[test]
    fn large_and_non_square_art_is_covered_without_enlarging_the_source() {
        let large = CoverSize::new(1040, 1280);
        assert_eq!(large.source(), 1280);
        assert_eq!(large.dimensions(640, 640), (640, 640));
        assert_eq!(large.dimensions(1540, 1280), (1271, 1056));
        let small = CoverSize::new(56, 64);
        assert_eq!(small.source(), 320);
        assert_eq!(small.dimensions(321, 240), (86, 64));
        assert_eq!(small.previous_bytes(320, 320), 96 * 96 * 4);
    }
}
