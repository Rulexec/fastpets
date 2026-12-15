//! Atlas layouts (openpets `codexV1SpriteLayout` / `codexV2SpriteLayout`)
//! and cell coordinates.

/// Which spritesheet grid a pet declares (`spriteVersionNumber` absent = V1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpriteVersion {
    /// 8×9 grid, 1536×1872 (no `spriteVersionNumber`).
    V1,
    /// 8×11 grid, 1536×2288 (`spriteVersionNumber: 2`; rows 9–10 are gaze
    /// cells, unused by fastpets).
    V2,
}

/// Frame cell geometry: every atlas is a grid of 192×208 cells, 8 columns
/// wide (openpets `codex-pets-core.ts`).
pub const FRAME_WIDTH: u32 = 192;
/// See [`FRAME_WIDTH`].
pub const FRAME_HEIGHT: u32 = 208;
/// See [`FRAME_WIDTH`].
pub const COLUMNS: u32 = 8;

/// The expected atlas grid for a sprite version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasLayout {
    /// Which version this layout describes.
    pub version: SpriteVersion,
    /// Grid width in cells (always 8).
    pub columns: u32,
    /// Grid height in cells (9 for V1, 11 for V2).
    pub rows: u32,
}

impl AtlasLayout {
    /// The V1 layout: 8×9 cells.
    pub const fn v1() -> Self {
        Self {
            version: SpriteVersion::V1,
            columns: COLUMNS,
            rows: 9,
        }
    }

    /// The V2 layout: 8×11 cells (rows 9–10 are gaze cells, unused).
    pub const fn v2() -> Self {
        Self {
            version: SpriteVersion::V2,
            columns: COLUMNS,
            rows: 11,
        }
    }

    /// The layout for a sprite version.
    pub const fn for_version(version: SpriteVersion) -> Self {
        match version {
            SpriteVersion::V1 => Self::v1(),
            SpriteVersion::V2 => Self::v2(),
        }
    }

    /// Exact atlas width in pixels (columns × 192 = 1536).
    pub const fn width(&self) -> u32 {
        self.columns * FRAME_WIDTH
    }

    /// Exact atlas height in pixels (rows × 208 = 1872 or 2288).
    pub const fn height(&self) -> u32 {
        self.rows * FRAME_HEIGHT
    }
}

/// Top-left pixel position of a cell in the grid:
/// `cell(row, col) = (col * 192, row * 208)`.
pub const fn cell(row: u32, col: u32) -> (u32, u32) {
    (col * FRAME_WIDTH, row * FRAME_HEIGHT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_dimensions() {
        let v1 = AtlasLayout::for_version(SpriteVersion::V1);
        let v2 = AtlasLayout::for_version(SpriteVersion::V2);
        assert_eq!(v1, AtlasLayout::v1());
        assert_eq!(v2, AtlasLayout::v2());
        assert_eq!((v1.width(), v1.height()), (1536, 1872));
        assert_eq!((v2.width(), v2.height()), (1536, 2288));
        assert_eq!(v1.rows, 9);
        assert_eq!(v2.rows, 11);
    }

    #[test]
    fn cell_coordinates() {
        assert_eq!(cell(0, 0), (0, 0));
        assert_eq!(cell(0, 7), (1344, 0));
        assert_eq!(cell(1, 0), (0, 208));
        assert_eq!(cell(8, 5), (960, 1664));
        assert_eq!(cell(10, 7), (1344, 2080));
    }
}
