//! What is on a machine's screen, as a picture.
//!
//! A machine made with `display` has a graphics card its firmware and its
//! system draw on. Its monitor writes what is on it to a file when asked
//! (the `screen` order); here that becomes a PNG.
//!
//! The answer is JSON with the PNG in base64, not the PNG itself, so that
//! it travels between members the way every other answer does.

use std::io::Write;

use anyhow::{Context, Result};
use axum::response::IntoResponse;
use base64::Engine;
use serde_json::json;

/// A PNG of `width` x `height` points from three bytes a point (red,
/// green, blue), line after line from the top.
pub fn png(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>> {
    let line = width as usize * 3;
    anyhow::ensure!(width != 0 && height != 0 && rgb.len() == line * height as usize, "the picture is not {width}x{height}");
    // Each line goes with a byte before it that says "as it is".
    let mut packed = flate2::write::ZlibEncoder::new(Vec::with_capacity(rgb.len() / 8), flate2::Compression::fast());
    for row in rgb.chunks_exact(line) {
        packed.write_all(&[0])?;
        packed.write_all(row)?;
    }
    let packed = packed.finish()?;

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |kind: &[u8; 4], body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(body);
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&crc.sum().to_be_bytes());
    };
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    // Eight bits a colour, red green blue, and the three fixed ways.
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &header);
    chunk(b"IDAT", &packed);
    chunk(b"IEND", &[]);
    Ok(out)
}

/// The width and height the monitor answered the `screen` order with.
fn size_said(answer: &str) -> Result<(u32, u32)> {
    let mut words = answer.split_whitespace().map(str::parse::<u32>);
    match (words.next(), words.next(), words.next()) {
        (Some(Ok(width)), Some(Ok(height)), None) => Ok((width, height)),
        _ => anyhow::bail!("the monitor answered \"{answer}\" where the size of the picture was expected"),
    }
}

async fn taken(id: &str) -> Result<serde_json::Value> {
    let file = format!("/var/lib/caiman/vms/{id}/screen.rgb");
    let answer = crate::vm::runner::order(id, &format!("screen {file}"), std::time::Duration::from_secs(10)).await?;
    let rgb = tokio::fs::read(&file).await.with_context(|| format!("reading {file}"));
    let _ = tokio::fs::remove_file(&file).await;
    let (width, height) = size_said(&answer)?;
    let picture = png(width, height, &rgb?)?;
    Ok(json!({ "width": width, "height": height, "png": base64::engine::general_purpose::STANDARD.encode(picture) }))
}

/// The screen of one of this node's machines, now.
pub async fn here(id: &str) -> axum::response::Response {
    let state = match crate::vm::state::VmState::load(id) {
        Ok(state) if !id.contains('/') && !id.contains("..") => state,
        _ => return (axum::http::StatusCode::NOT_FOUND, axum::Json(json!({ "error": "not found" }))).into_response(),
    };
    let not_now = |why: String| (axum::http::StatusCode::CONFLICT, axum::Json(json!({ "error": why }))).into_response();
    if !state.display {
        return not_now(format!("{} has no screen: stop it and give it one (caimanos vm set {} --display on)", state.name, state.name));
    }
    if !state.is_alive() {
        return not_now(format!("{} is not running: there is nothing on its screen", state.name));
    }
    match taken(id).await {
        Ok(picture) => axum::Json(picture).into_response(),
        Err(e) => not_now(format!("the screen of {} could not be read: {e:#}", state.name)),
    }
}

/// What is done at a machine's keyboard and mouse, in order, each as a
/// word the monitor reads (its `input` order): `+KeyA` and `-KeyA` press
/// and release a key, `m10,-4` moves the mouse, `b1` holds its left
/// button, `w1` turns its wheel.
#[derive(serde::Deserialize, serde::Serialize)]
pub struct Input {
    pub events: Vec<String>,
}

/// Events in one request, at most: the keyboard holds a few hundred bytes
/// for a system that is slow to read them, and drops the rest.
const MOST_EVENTS: usize = 64;

/// The line for the monitor, or why these are not events. The monitor
/// reads the words; here only what would break its line is turned away.
fn line_of(events: &[String]) -> Result<String, String> {
    if events.is_empty() {
        return Err("nothing to do: give events, such as +KeyA and -KeyA".into());
    }
    if events.len() > MOST_EVENTS {
        return Err(format!("{} events at once: at most {MOST_EVENTS}, and then ask again", events.len()));
    }
    if let Some(wrong) = events.iter().find(|e| e.is_empty() || e.len() > 32 || !e.chars().all(|c| c.is_ascii_alphanumeric() || "+-,".contains(c))) {
        return Err(format!("\"{}\" is not an event", wrong.chars().take(40).collect::<String>()));
    }
    Ok(format!("input {}", events.join(" ")))
}

/// Keys and mouse for one of this node's machines.
pub async fn input_here(id: &str, input: Input) -> axum::response::Response {
    let state = match crate::vm::state::VmState::load(id) {
        Ok(state) if !id.contains('/') && !id.contains("..") => state,
        _ => return (axum::http::StatusCode::NOT_FOUND, axum::Json(json!({ "error": "not found" }))).into_response(),
    };
    let refused = |status, why: String| (status, axum::Json(json!({ "error": why }))).into_response();
    let line = match line_of(&input.events) {
        Ok(line) => line,
        Err(why) => return refused(axum::http::StatusCode::BAD_REQUEST, why),
    };
    if !state.display {
        return refused(axum::http::StatusCode::CONFLICT, format!("{} has no keyboard or mouse: they come with a screen (stop it, and caimanos vm set {} --display on)", state.name, state.name));
    }
    if !state.is_alive() {
        return refused(axum::http::StatusCode::CONFLICT, format!("{} is not running", state.name));
    }
    match crate::vm::runner::order(id, &line, std::time::Duration::from_secs(5)).await {
        Ok(_) => axum::Json(json!({ "done": input.events.len() })).into_response(),
        // What the monitor refuses is a word it does not know: the caller's mistake.
        Err(e) => refused(axum::http::StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_png_holds_the_picture_it_was_made_of() {
        // Two by two: red, green, blue, white.
        let rgb = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
        let file = png(2, 2, &rgb).unwrap();
        assert_eq!(&file[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        // IHDR: 13 bytes, the size, and its checksum as any reader reckons it.
        assert_eq!(&file[8..16], &[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        assert_eq!(&file[16..24], &[0, 0, 0, 2, 0, 0, 0, 2]);
        assert_eq!(&file[24..29], &[8, 2, 0, 0, 0]);
        let mut crc = flate2::Crc::new();
        crc.update(&file[12..29]);
        assert_eq!(&file[29..33], &crc.sum().to_be_bytes());
        // IDAT unpacks to the lines, each after its zero.
        let len = u32::from_be_bytes(file[33..37].try_into().unwrap()) as usize;
        assert_eq!(&file[37..41], b"IDAT");
        let mut lines = Vec::new();
        flate2::read::ZlibDecoder::new(&file[41..41 + len]).read_to_end(&mut lines).unwrap();
        assert_eq!(lines, [&[0u8][..], &rgb[..6], &[0], &rgb[6..]].concat());
        // And it ends as a PNG ends.
        assert_eq!(&file[file.len() - 12..], &[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
    }

    #[test]
    fn events_become_one_line_for_the_monitor() {
        let words = |list: &[&str]| list.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(line_of(&words(&["+ControlLeft", "+KeyA", "-KeyA", "-ControlLeft", "m-10,4", "b1", "w-1"])).unwrap(), "input +ControlLeft +KeyA -KeyA -ControlLeft m-10,4 b1 w-1");
        // Nothing that could end the line or begin another order.
        for wrong in [&["+KeyA quit"][..], &["+KeyA\nquit"], &[""], &[]] {
            assert!(line_of(&words(wrong)).is_err(), "{wrong:?}");
        }
        assert!(line_of(&vec!["+KeyA".to_string(); MOST_EVENTS + 1]).unwrap_err().contains("at most 64"));
    }

    #[test]
    fn a_picture_of_the_wrong_size_is_refused() {
        assert!(png(2, 2, &[0; 11]).is_err());
        assert!(png(0, 2, &[]).is_err());
    }

    #[test]
    fn the_size_is_what_the_monitor_said_and_nothing_else() {
        assert_eq!(size_said("1280 800").unwrap(), (1280, 800));
        assert!(size_said("1280").is_err());
        assert!(size_said("stopped").is_err());
        assert!(size_said("1280 800 32").is_err());
    }
}
