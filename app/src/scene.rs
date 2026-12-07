//! `drgnx scene NAME --out DIR [--scale 1|2] [--theme dark|light|hc]`: a named look scene drawn off screen at 1440 by
//! 900 logical px, written as `NAME.png` and `NAME-facts.json` (the geometry the rows assert).
//!
//! A scene is the live window's picture: the same function draws it ([`crate::draw::window_scene`]) and the same compose
//! puts it in pixels (`glitnir::backing`), so a scene's side-by-side is a statement about the live window. Only the
//! window's frames and the project's name are drawn: the title row, tabs, breadcrumb and status bar are documents, which
//! the UI plan's Task 15 adds with their scenes. So the scenes are the three window scenes, one per theme.

use crate::draw::window_scene;
use crate::frame::UNTITLED;
use crate::frames::{CARD_AGENT, CARD_EDITOR, CARD_EXPLORER, cards};
use glitnir::atlas::with_shared;
use glitnir::backing::Backing;
use glitnir::frames::gap_px;
use kvardi::{Lp, Scale};
use mot::{Theme, Token};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

/// The scenes, each with the theme it shows.
pub const SCENES: [(&str, &str); 3] = [
    ("window-dark", "dark"),
    ("window-light", "light"),
    ("window-hc", "high-contrast"),
];

/// A scene's size in logical px.
pub const SIZE: (i32, i32) = (1440, 900);

/// What `drgnx scene` was asked for.
#[derive(Debug, PartialEq, Eq)]
pub struct SceneArgs {
    pub name: String,
    pub out: PathBuf,
    /// 1 or 2.
    pub scale: u32,
    /// `dark`, `light` or `hc`: instead of the scene's own.
    pub theme: Option<String>,
}

impl SceneArgs {
    /// The arguments after `scene`.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<SceneArgs> {
        let (mut name, mut out, mut scale, mut theme) = (None, None, 1, None);
        let mut it = args.into_iter();
        let value = |it: &mut dyn Iterator<Item = OsString>, opt: &str| {
            it.next()
                .and_then(|v| v.into_string().ok())
                .ok_or_else(|| villa::Error::invalid(format!("{opt} needs a value.")))
        };
        while let Some(a) = it.next() {
            match a.to_str() {
                Some("--out") => out = Some(PathBuf::from(value(&mut it, "--out")?)),
                Some("--scale") => {
                    scale = match value(&mut it, "--scale")?.as_str() {
                        "1" => 1,
                        "2" => 2,
                        other => {
                            return Err(villa::Error::invalid(format!(
                                "--scale is 1 or 2, not {other}."
                            )));
                        }
                    }
                }
                Some("--theme") => theme = Some(value(&mut it, "--theme")?),
                Some(s) if s.starts_with("--") => {
                    return Err(villa::Error::invalid(format!(
                        "{s} is not an option of drgnx scene."
                    )));
                }
                _ => {
                    if name.replace(a.to_string_lossy().into_owned()).is_some() {
                        return Err(villa::Error::invalid("drgnx scene draws one scene."));
                    }
                }
            }
        }
        Ok(SceneArgs {
            name: name.ok_or_else(|| villa::Error::invalid("drgnx scene needs a scene's name."))?,
            out: out.ok_or_else(|| villa::Error::invalid("drgnx scene needs --out DIR."))?,
            scale,
            theme,
        })
    }
}

/// One drawn scene.
pub struct Rendered {
    pub size: (i32, i32),
    /// Premultiplied ARGB, opaque.
    pub px: Vec<u32>,
    pub facts: Value,
}

fn theme_named(name: &str) -> villa::Result<Theme> {
    let full = match name {
        "hc" => "high-contrast",
        other => other,
    };
    Theme::builtin()
        .into_iter()
        .find(|t| t.name() == full)
        .ok_or_else(|| villa::Error::invalid(format!("There is no theme {name}.")))
}

/// Draw scene NAME at SCALE (1 or 2) in THEME (the scene's own when none).
pub fn render(name: &str, scale: u32, theme: Option<&str>) -> villa::Result<Rendered> {
    let Some((_, own)) = SCENES.iter().find(|(n, _)| *n == name) else {
        let names: Vec<&str> = SCENES.iter().map(|(n, _)| *n).collect();
        return Err(villa::Error::invalid(format!(
            "There is no scene {name}: the scenes are {}.",
            names.join(", ")
        )));
    };
    let theme = theme_named(theme.unwrap_or(own))?;
    let s = Scale {
        output: scale as f32,
        ..Scale::default()
    };
    let size = (Lp(SIZE.0 as f32).to_px(&s).0, Lp(SIZE.1 as f32).to_px(&s).0);
    let cards = cards(size, &theme, &s);
    // the live window's scene and compose: the editor with no project and the shipped fonts
    let fonts = stafr::Fonts::open(&stafr::FontSettings::default())?;
    let mut lines = stafr::LineCache::new(16);
    let scene = with_shared(|a| window_scene(size, UNTITLED, &theme, &s, &fonts, &mut lines, a))?;
    let mut backing = Backing::new(size.0, size.1);
    backing.compose(Some(&scene), theme.colour(Token::Gap).to_argb());
    let px = backing.pixels().to_vec();
    let card_name = |id: u64| match id {
        CARD_EXPLORER => "explorer",
        CARD_EDITOR => "editor",
        CARD_AGENT => "agent",
        _ => "card",
    };
    let facts = json!({
        "scene": name,
        "theme": theme.name(),
        "scale": scale,
        "size": [size.0, size.1],
        "gap": gap_px(&s),
        "radius": theme.metric(Token::RCard).to_px(&s).0,
        "cards": cards.iter().map(|(id, r)| json!({
            "id": id, "name": card_name(*id), "x": r.x, "y": r.y, "w": r.w, "h": r.h,
        })).collect::<Vec<_>>(),
    });
    Ok(Rendered { size, px, facts })
}

/// The scene as a PNG.
pub fn png(r: &Rendered) -> villa::Result<Vec<u8>> {
    let png_error = |e: png::EncodingError| {
        villa::Error::internal("The scene could not be encoded as a PNG.")
            .with_detail(e.to_string())
    };
    let (w, h) = (r.size.0 as u32, r.size.1 as u32);
    let mut rgb = Vec::with_capacity(r.px.len() * 3);
    for p in &r.px {
        rgb.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(png_error)?;
    writer.write_image_data(&rgb).map_err(png_error)?;
    writer.finish().map_err(png_error)?;
    Ok(out)
}

/// Draw the scene A asks for and write its two files.
pub fn run(a: &SceneArgs) -> villa::Result<ExitCode> {
    let r = render(&a.name, a.scale, a.theme.as_deref())?;
    let out = std::path::absolute(&a.out).map_err(|e| {
        villa::Error::invalid(format!("{} is no path.", a.out.display())).with_source(e)
    })?;
    let write = |file: String, bytes: &[u8]| {
        let path = out.join(file);
        eitri::replace_file(&path, bytes).map_err(|e| {
            villa::Error::io(format!("{} could not be written.", path.display()))
                .with_detail(e.to_string())
        })
    };
    write(format!("{}.png", a.name), &png(&r)?)?;
    let facts = serde_json::to_vec_pretty(&r.facts)
        .map_err(|e| villa::Error::internal("The facts could not be written.").with_source(e))?;
    write(format!("{}-facts.json", a.name), &facts)?;
    Ok(ExitCode::SUCCESS)
}
