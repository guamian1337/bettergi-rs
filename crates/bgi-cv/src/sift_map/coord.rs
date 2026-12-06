/// Teyvat map layout defaults (`BetterGenshinImpact/GameTask/Common/Map/Maps/TeyvatMap.cs`).
/// Note: 15-row (`3840px`) 256-level assets use `TEYVAT_MAP_UP_ROWS_15 = 7`;
/// newer 19-row (`4864px`) Snezhnaya assets use `TEYVAT_MAP_UP_ROWS_19 = 11`.
pub const TEYVAT_MAP_ROWS: i32 = 19;
pub const TEYVAT_MAP_COLS: i32 = 22;
pub const TEYVAT_MAP_UP_ROWS_15: i32 = 7;
pub const TEYVAT_MAP_UP_ROWS_19: i32 = 11;
pub const TEYVAT_MAP_LEFT_COLS: i32 = 15;
pub const TEYVAT_BLOCK_WIDTH_2048: i32 = 2048;
pub const BIGMAP_256_SCALE_TO_2048: f32 = 8.0;

#[derive(Debug, Clone, Copy)]
pub struct TeyvatCoordTransform {
    pub origin_x: f32,
    pub origin_y: f32,
    pub block_scale_to_1024: f32,
}

impl Default for TeyvatCoordTransform {
    fn default() -> Self {
        Self::for_up_rows(TEYVAT_MAP_UP_ROWS_19)
    }
}

impl TeyvatCoordTransform {
    pub fn for_up_rows(up_rows: i32) -> Self {
        Self {
            origin_x: ((TEYVAT_MAP_LEFT_COLS + 1) * TEYVAT_BLOCK_WIDTH_2048) as f32,
            origin_y: ((up_rows + 1) * TEYVAT_BLOCK_WIDTH_2048) as f32,
            block_scale_to_1024: (TEYVAT_BLOCK_WIDTH_2048 as f32) / 1024.0,
        }
    }

    pub fn from_grid(up_rows: i32, left_cols: i32, block_width: i32) -> Self {
        Self {
            origin_x: ((left_cols + 1) * block_width) as f32,
            origin_y: ((up_rows + 1) * block_width) as f32,
            block_scale_to_1024: (block_width as f32) / 1024.0,
        }
    }

    pub fn image_to_game(&self, img_x: f32, img_y: f32) -> (f32, f32) {
        (
            (self.origin_x - img_x) / self.block_scale_to_1024,
            (self.origin_y - img_y) / self.block_scale_to_1024,
        )
    }

    pub fn game_to_image(&self, game_x: f32, game_y: f32) -> (f32, f32) {
        (
            self.origin_x - game_x * self.block_scale_to_1024,
            self.origin_y - game_y * self.block_scale_to_1024,
        )
    }
}

/// 场景地图类型（对齐 C# `BetterGenshinImpact/GameTask/Common/Map/Maps/Base/MapTypes.cs`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SceneMapKind {
    #[default]
    Teyvat,
    TheChasm,
    Enkanomiya,
    SeaOfBygoneEras,
    AncientSacredMountain,
    TempleOfSpace,
    MoonCanon,
}

/// 非提瓦特子地图网格参数（对齐 C# 各 `*Map.cs`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubMapSpec {
    pub rows: i32,
    pub cols: i32,
    pub up_rows: i32,
    pub left_cols: i32,
    pub block_width: i32,
}

impl SceneMapKind {
    pub fn from_name(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Some(Self::Teyvat);
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "teyvat" => Some(Self::Teyvat),
            "thechasm" | "the_chasm" | "chasm" => Some(Self::TheChasm),
            "enkanomiya" => Some(Self::Enkanomiya),
            "seaofbygoneeras" | "sea_of_bygone_eras" => Some(Self::SeaOfBygoneEras),
            "ancientsacredmountain" | "ancient_sacred_mountain" => {
                Some(Self::AncientSacredMountain)
            }
            "templeofspace" | "temple_of_space" => Some(Self::TempleOfSpace),
            "mooncanon" | "moon_canon" => Some(Self::MoonCanon),
            _ => match trimmed {
                "提瓦特" | "提瓦特大陆" => Some(Self::Teyvat),
                "层岩巨渊" | "层岩巨渊·地下矿区" | "地下矿区" => Some(Self::TheChasm),
                "渊下宫" | "渊下宮" => Some(Self::Enkanomiya),
                "旧日之海" => Some(Self::SeaOfBygoneEras),
                "远古圣山" => Some(Self::AncientSacredMountain),
                "空之神殿" | "空间神殿" => Some(Self::TempleOfSpace),
                "霜月" | "月之典" => Some(Self::MoonCanon),
                _ => None,
            },
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Teyvat => "Teyvat",
            Self::TheChasm => "TheChasm",
            Self::Enkanomiya => "Enkanomiya",
            Self::SeaOfBygoneEras => "SeaOfBygoneEras",
            Self::AncientSacredMountain => "AncientSacredMountain",
            Self::TempleOfSpace => "TempleOfSpace",
            Self::MoonCanon => "MoonCanon",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Teyvat => "提瓦特大陆",
            Self::TheChasm => "层岩巨渊",
            Self::Enkanomiya => "渊下宫",
            Self::SeaOfBygoneEras => "旧日之海",
            Self::AncientSacredMountain => "远古圣山",
            Self::TempleOfSpace => "空之神殿",
            Self::MoonCanon => "霜月",
        }
    }

    pub fn is_teyvat(self) -> bool {
        self == Self::Teyvat
    }

    pub fn submap_spec(self) -> Option<SubMapSpec> {
        match self {
            Self::Teyvat => None,
            Self::TheChasm => Some(SubMapSpec {
                rows: 2,
                cols: 2,
                up_rows: 1,
                left_cols: 1,
                block_width: 1024,
            }),
            Self::Enkanomiya => Some(SubMapSpec {
                rows: 3,
                cols: 3,
                up_rows: 1,
                left_cols: 1,
                block_width: 1024,
            }),
            Self::SeaOfBygoneEras => Some(SubMapSpec {
                rows: 3,
                cols: 4,
                up_rows: 2,
                left_cols: 5,
                block_width: 1024,
            }),
            Self::AncientSacredMountain => Some(SubMapSpec {
                rows: 4,
                cols: 4,
                up_rows: 1,
                left_cols: 1,
                block_width: 1024,
            }),
            Self::TempleOfSpace => Some(SubMapSpec {
                rows: 4,
                cols: 3,
                up_rows: 1,
                left_cols: 1,
                block_width: 1024,
            }),
            Self::MoonCanon => Some(SubMapSpec {
                rows: 9,
                cols: 17,
                up_rows: 3,
                left_cols: 10,
                block_width: 1024,
            }),
        }
    }

    pub fn coord_transform(self) -> TeyvatCoordTransform {
        match self.submap_spec() {
            Some(spec) => {
                TeyvatCoordTransform::from_grid(spec.up_rows, spec.left_cols, spec.block_width)
            }
            None => TeyvatCoordTransform::default(),
        }
    }

    pub fn all() -> &'static [Self] {
        &[
            Self::Teyvat,
            Self::TheChasm,
            Self::Enkanomiya,
            Self::SeaOfBygoneEras,
            Self::AncientSacredMountain,
            Self::TempleOfSpace,
            Self::MoonCanon,
        ]
    }
}
