//! The Rust half of the component library in ui/components: what the .slint files ask Rust for
//! (geometry, the dial's timeline, sparkline paths, the accent family, the backdrop's pours).
//!
//! Every window that uses the library calls `install_components!(ui)` once after creating it,
//! and `apply_theme!(ui, dark, accent)` whenever the theme setting changes. The macros name the
//! generated Slint types (`Motion`, `DialGeom`, ...) so they work for any compiled .slint file
//! that exports the library's globals.
pub use optima_core::theming::boost_dial;
use boost_dial::{BoostDialLabel, BoostDialMode};

pub mod ambient;
pub mod dial_geom;
pub mod spark;
pub mod theme;

/// The dial's mode as the .slint side counts it: 0 Off, 1 Enabling, 2 On, 3 Disabling.
pub fn dial_mode(mode: i32) -> BoostDialMode {
    match mode {
        1 => BoostDialMode::Enabling,
        2 => BoostDialMode::On,
        3 => BoostDialMode::Disabling,
        _ => BoostDialMode::Off,
    }
}

pub fn dial_label(label: BoostDialLabel) -> i32 {
    match label {
        BoostDialLabel::Boost => 0,
        BoostDialLabel::Igniting => 1,
        BoostDialLabel::Engaged => 2,
        BoostDialLabel::Cooling => 3,
    }
}

/// Wires the library's globals into a window: the motion clock, the dial's geometry and timeline,
/// the sparkline paths. The window's .slint file must export `Motion`, `DialGeom`, `DialMath` and
/// `Charts`, and the generated types (`PlateGeom`, `DialFrame`, `SparkGeom` too) must be in scope.
#[macro_export]
macro_rules! install_components {
    ($ui:expr) => {{
        use ::slint::{ComponentHandle as _, Model as _};
        use $crate::components::{boost_dial, dial_geom, dial_label, dial_mode, spark};
        let ui = &$ui;

        let started = ::std::time::Instant::now();
        ui.global::<Motion>().on_now(move || started.elapsed().as_millis() as i64);

        let geom = ui.global::<DialGeom>();
        geom.set_drive(dial_geom::drive_gear().into());
        geom.set_small(dial_geom::small_gear().into());
        geom.set_nut(dial_geom::hex_nut().into());
        geom.set_ticks(dial_geom::ticks().into());
        geom.set_grille(dial_geom::grille().into());
        geom.set_focus_ring(dial_geom::focus_ring().into());
        let plates: ::std::vec::Vec<PlateGeom> = dial_geom::armour()
            .into_iter()
            .map(|p| PlateGeom {
                shape: p.shape.into(),
                seam: p.seam.into(),
                crack: p.crack.into(),
                bx: p.bbox.0 as f32,
                by: p.bbox.1 as f32,
                bw: p.bbox.2 as f32,
                bh: p.bbox.3 as f32,
                ox: p.out.0 as f32,
                oy: p.out.1 as f32,
                r1x: p.rivet_a.0 as f32,
                r1y: p.rivet_a.1 as f32,
                r2x: p.rivet_b.0 as f32,
                r2y: p.rivet_b.1 as f32,
            })
            .collect();
        geom.set_plates(::slint::ModelRc::new(::slint::VecModel::from(plates)));

        let math = ui.global::<DialMath>();
        math.on_frame(|mode, t, ran| {
            let f = boost_dial::at(dial_mode(mode), t as f64, ran as f64);
            DialFrame {
                drive: f.drive as f32,
                heat: f.heat as f32,
                lit: f.lit as f32,
                aura: f.aura as f32,
                sparks: f.sparks as f32,
                embers: f.embers as f32,
                flare: f.flare as f32,
                shake_x: f.shake_x as f32,
                shake_y: f.shake_y as f32,
                particle: f.particle_ms as f32,
                label: dial_label(f.label),
                label_opacity: f.label_opacity as f32,
            }
        });
        math.on_plate_out(|mode, t, k| boost_dial::plate_out(dial_mode(mode), t as f64, k) as f32);
        math.on_gear_heat(|mode, t, k| boost_dial::gear_heat(dial_mode(mode), t as f64, k) as f32);

        ui.global::<Charts>().on_sparkline(|values, w, h, has_min, min, has_max, max, _revision| {
            let values: ::std::vec::Vec<f64> = values.iter().map(f64::from).collect();
            let g = spark::geometry(
                &values,
                w as f64,
                h as f64,
                has_min.then_some(min as f64),
                has_max.then_some(max as f64),
            );
            SparkGeom { line: g.line.into(), area: g.area.into(), last_x: g.last.0, last_y: g.last.1 }
        });
    }};
}

/// Puts the theme on a window: `dark` (else light) and the user's accent (`Option<&str>` hex, an
/// unreadable one is the default gold).
#[macro_export]
macro_rules! apply_theme {
    ($ui:expr, $dark:expr, $accent:expr) => {{
        use ::slint::ComponentHandle as _;
        use $crate::components::theme::{accent_family, color};
        let dark: bool = $dark;
        let family = accent_family($accent, dark);
        let theme = $ui.global::<Theme>();
        theme.set_dark(dark);
        theme.set_accent(color(family.base));
        theme.set_accent_hover(color(family.hover));
        theme.set_accent_pressed(color(family.pressed));
        theme.set_accent_glow(color(family.glow));
        theme.set_on_accent(color(family.on_accent));
    }};
}

/// The backdrop's pools for `AmbientField.pools`: `ambient_model!(ambient.at(now), accent, cool)`
/// with the accent and the cool colour (Theme.info) as `slint::Color`.
#[macro_export]
macro_rules! ambient_model {
    ($pools:expr, $accent:expr, $cool:expr) => {{
        let (accent, cool): (::slint::Color, ::slint::Color) = ($accent, $cool);
        let pools: ::std::vec::Vec<AmbientPool> = $pools
            .iter()
            .map(|p| AmbientPool {
                x: p.x as f32,
                y: p.y as f32,
                rx: p.rx as f32,
                ry: p.ry as f32,
                color: $crate::components::ambient::pool_color(*p, accent.as_argb_encoded(), cool.as_argb_encoded()),
            })
            .collect();
        ::slint::ModelRc::new(::slint::VecModel::from(pools))
    }};
}
