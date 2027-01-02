//! Vocabulary shared by the engine, the WM and the look: ids, outputs, materials, layer-shell types.
//!
//! Depends only on `poise-math`. No policy and no window-management state.

pub mod config_report;
pub mod effect;
pub mod font;
pub mod glass;
pub mod id;
pub mod idle;
pub mod input;
pub mod layer;
pub mod look;
pub mod output;
pub mod part_style;
pub mod pointer;
pub mod privacy;
pub mod setting;
pub mod shortcuts;
pub mod text;
pub mod title_bar;
pub mod wallpaper;
pub mod window_effects;
pub mod workspace;

pub use config_report::{ConfigProblem, ConfigReport, InForce};
pub use effect::{EffectShape, InputRegionOp, MAX_EFFECT_SHAPES};
pub use font::{FontDescription, FontStyle};
pub use glass::{
    FillKey, GlassSurfaceKind, LayerEffects, LayerEffectsError, parse_hex_rgb, parse_hex_rgba,
};
pub use id::{OutputId, SurfaceId, WindowId};
pub use idle::InhibitIdle;
pub use layer::{
    LayerAnchor, LayerArrangement, LayerExclusiveZone, LayerKeyboardInteractivity, LayerMargins,
    LayerPlane, LayerSpec, arrange_layers,
};
pub use look::LookKind;
pub use output::{
    AdaptiveSync, DisabledOutput, OutputDirective, OutputModeInfo, OutputTransform,
    parse_output_directive, parse_output_directives, split_output_directives,
};
pub use part_style::{Material, PartStyle, PartStyles, StylePatch, StyledPart};
pub use pointer::HideCursor;
pub use privacy::Privacy;
pub use setting::{
    BadValue, Border, CornerShape, EdgeAnimation, EdgeSettings, MotionKind, MotionTime, NextWindow,
    PinCorner, PinSize, Setting, ShadowsUnder, TabStyle, Tone, number,
};
pub use shortcuts::{AskedShortcut, ShortcutId, ShortcutNews, ShortcutSession, ShortcutState};
pub use text::{FontFamily, TextFont, TextMeasure, TextRender};
pub use title_bar::{TitleAlign, TitleBars, TitleClass, TitleColors};
pub use wallpaper::Wallpaper;
pub use window_effects::{MAX_BLUR_PASSES, WindowBlur, WindowDim, WindowShadow};
pub use workspace::{WorkspaceInfo, WorkspaceKey};
