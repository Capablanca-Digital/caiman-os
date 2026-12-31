//! A machine's screen, watched: what changes on it, as it changes, for
//! whoever sits in front of it, and what they do at the keyboard and with
//! the mouse on the way back.
//!
//! Asked for on the control socket with the order `screen-watch`. After
//! the usual `ok` line the connection is no longer lines and answers:
//!
//! To the watcher, messages of one letter and what goes with it (numbers
//! are two bytes each, low byte first):
//!
//!   S width height             the screen has this size now; all of it
//!                              follows, in pieces
//!   P x y width height points  a piece of the screen that changed: three
//!                              bytes a point (red, green, blue), line
//!                              after line from the top
//!   N                          there is nothing on the screen (the
//!                              machine has turned it off, or not yet on)
//!
//! From the watcher, lines of the words the order `input` takes
//! (`+KeyA -KeyA m10,-4 b1 w1`). A line with a mistake in it does nothing.
//!
//! The screen is looked at some twenty times a second and compared with
//! what the watcher was last sent, tile by tile. A watcher that reads
//! slowly is not sent a queue of stale pictures: the next look waits for
//! the last piece to be taken, and then sends what differs by then.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::device::display::Screen;

/// The side of the squares the screen is compared by.
const TILE: usize = 64;
/// Between one look at the screen and the next.
const LOOK_EVERY: Duration = Duration::from_millis(50);
/// Watchers of one machine at once. Each costs a copy of its screen.
pub const MOST_WATCHERS: usize = 4;

static WATCHERS: AtomicUsize = AtomicUsize::new(0);

/// A place among the watchers, given back when dropped.
pub struct Place(bool);

impl Place {
    pub fn take() -> Option<Place> {
        WATCHERS.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < MOST_WATCHERS).then_some(n + 1)).ok().map(|_| Place(true))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        // A place made by hand (in a test) was not counted.
        if self.0 {
            WATCHERS.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// A piece of the screen: where it starts and how large it is, in points.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct Piece {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// The pieces in which `now` differs from `before`, two pictures of
/// `width` x `height` points at three bytes a point. Whole tiles, with
/// neighbours along a line joined, and a run that goes on unchanged in
/// the line of tiles below joined to it too.
pub fn changed(before: &[u8], now: &[u8], width: usize, height: usize) -> Vec<Piece> {
    let mut done: Vec<Piece> = Vec::new();
    // The pieces that reach the bottom of the band above: they may grow.
    let mut open: Vec<Piece> = Vec::new();
    for top in (0..height).step_by(TILE) {
        let tall = TILE.min(height - top);
        let differs = |left: usize| {
            let wide = TILE.min(width - left);
            (top..top + tall).any(|y| {
                let at = (y * width + left) * 3;
                before[at..at + wide * 3] != now[at..at + wide * 3]
            })
        };
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for left in (0..width).step_by(TILE) {
            if differs(left) {
                let right = (left + TILE).min(width);
                match runs.last_mut() {
                    Some(run) if run.1 == left => run.1 = right,
                    _ => runs.push((left, right)),
                }
            }
        }
        let mut still_open = Vec::new();
        for (left, right) in runs {
            match open.iter().position(|p| p.x == left && p.x + p.width == right) {
                Some(n) => {
                    let mut piece = open.swap_remove(n);
                    piece.height += tall;
                    still_open.push(piece);
                }
                None => still_open.push(Piece { x: left, y: top, width: right - left, height: tall }),
            }
        }
        done.append(&mut open);
        open = still_open;
    }
    done.append(&mut open);
    done
}

/// The message that carries one piece of `rgb`, a picture `width` points wide.
fn piece_message(rgb: &[u8], width: usize, piece: Piece) -> Vec<u8> {
    let mut message = Vec::with_capacity(9 + piece.width * piece.height * 3);
    message.push(b'P');
    for number in [piece.x, piece.y, piece.width, piece.height] {
        message.extend_from_slice(&(number as u16).to_le_bytes());
    }
    for y in piece.y..piece.y + piece.height {
        let at = (y * width + piece.x) * 3;
        message.extend_from_slice(&rgb[at..at + piece.width * 3]);
    }
    message
}

/// Serve one watcher until it goes away. `input` is given each line it
/// sends. Returns when the connection ends.
pub fn serve(mut stream: UnixStream, reading: BufReader<UnixStream>, screen: Arc<Screen>, input: impl Fn(&str) + Send + 'static, _place: Place) {
    let gone = Arc::new(AtomicBool::new(false));
    {
        let gone = Arc::clone(&gone);
        let _ = std::thread::Builder::new().name("screen-watcher-input".into()).spawn(move || {
            for line in reading.lines().map_while(Result::ok) {
                input(&line);
            }
            gone.store(true, Ordering::SeqCst);
        });
    }
    // What the watcher has: the size, and the picture. None: told there is nothing.
    let mut has: Option<(usize, usize, Vec<u8>)> = None;
    let mut told_nothing = false;
    while !gone.load(Ordering::SeqCst) {
        let sent = match screen.picture() {
            Ok(picture) => {
                let (width, height) = (picture.width as usize, picture.height as usize);
                told_nothing = false;
                let mut out = Vec::new();
                let pieces = match &has {
                    Some((w, h, before)) if (*w, *h) == (width, height) => changed(before, &picture.rgb, width, height),
                    _ => {
                        out.push(b'S');
                        out.extend_from_slice(&(width as u16).to_le_bytes());
                        out.extend_from_slice(&(height as u16).to_le_bytes());
                        vec![Piece { x: 0, y: 0, width, height }]
                    }
                };
                for piece in pieces {
                    out.extend(piece_message(&picture.rgb, width, piece));
                }
                has = Some((width, height, picture.rgb));
                if out.is_empty() { Ok(()) } else { stream.write_all(&out) }
            }
            Err(_) if !told_nothing => {
                (has, told_nothing) = (None, true);
                stream.write_all(b"N")
            }
            Err(_) => Ok(()),
        };
        if sent.is_err() {
            break;
        }
        std::thread::sleep(LOOK_EVERY);
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: usize, height: usize) -> Vec<u8> {
        vec![0u8; width * height * 3]
    }

    fn point(rgb: &mut [u8], width: usize, x: usize, y: usize) {
        rgb[(y * width + x) * 3] = 0xFF;
    }

    #[test]
    fn nothing_changed_is_no_pieces_and_a_point_is_its_tile() {
        let (w, h) = (1280, 800);
        let before = picture(w, h);
        assert!(changed(&before, &before, w, h).is_empty());
        let mut now = before.clone();
        point(&mut now, w, 70, 130);
        assert_eq!(changed(&before, &now, w, h), [Piece { x: 64, y: 128, width: 64, height: 64 }]);
    }

    #[test]
    fn neighbours_are_joined_along_and_down() {
        let (w, h) = (1280, 800);
        let before = picture(w, h);
        let mut now = before.clone();
        // Two tiles side by side, in two bands one under the other: one piece.
        for (x, y) in [(10, 10), (100, 20), (20, 100), (120, 120)] {
            point(&mut now, w, x, y);
        }
        // And one far away, by itself.
        point(&mut now, w, 1279, 799);
        let mut pieces = changed(&before, &now, w, h);
        pieces.sort_by_key(|p| (p.y, p.x));
        // The last band is what is left of 800 after twelve of 64: 32 lines.
        assert_eq!(pieces, [Piece { x: 0, y: 0, width: 128, height: 128 }, Piece { x: 1216, y: 768, width: 64, height: 32 }]);
    }

    #[test]
    fn a_run_that_changes_shape_is_not_joined() {
        let (w, h) = (256, 192);
        let before = picture(w, h);
        let mut now = before.clone();
        point(&mut now, w, 0, 0);
        point(&mut now, w, 0, 64);
        point(&mut now, w, 64, 64);
        point(&mut now, w, 0, 128);
        let mut pieces = changed(&before, &now, w, h);
        pieces.sort_by_key(|p| (p.y, p.x));
        assert_eq!(pieces, [Piece { x: 0, y: 0, width: 64, height: 64 }, Piece { x: 0, y: 64, width: 128, height: 64 }, Piece { x: 0, y: 128, width: 64, height: 64 }]);
        // Every point that differs is in some piece, on a screen whose size is no multiple of the tile.
        let (w, h) = (100, 70);
        let before = picture(w, h);
        let mut now = before.clone();
        point(&mut now, w, 99, 69);
        assert_eq!(changed(&before, &now, w, h), [Piece { x: 64, y: 64, width: 36, height: 6 }]);
    }

    #[test]
    fn a_piece_travels_with_where_it_goes_and_its_points() {
        let w = 4;
        let rgb: Vec<u8> = (0..4 * 3 * 3).map(|n| n as u8).collect();
        let message = piece_message(&rgb, w, Piece { x: 1, y: 1, width: 2, height: 2 });
        assert_eq!(&message[..9], &[b'P', 1, 0, 1, 0, 2, 0, 2, 0]);
        assert_eq!(&message[9..], &[15, 16, 17, 18, 19, 20, 27, 28, 29, 30, 31, 32]);
    }

    #[test]
    fn a_watcher_is_sent_the_screen_and_then_what_changes_and_its_keys_are_heard() {
        use std::io::Read;
        let screen = Screen::turned_on(128, 96);
        let (ours, theirs) = UnixStream::pair().unwrap();
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let hears = Arc::clone(&heard);
        let reading = BufReader::new(theirs.try_clone().unwrap());
        let watched = Arc::clone(&screen);
        let serving = std::thread::spawn(move || serve(theirs, reading, watched, move |line| hears.lock().unwrap().push(line.to_string()), Place(false)));
        let mut ours_reading = ours.try_clone().unwrap();
        let mut read = |n: usize| {
            let mut bytes = vec![0u8; n];
            ours_reading.read_exact(&mut bytes).unwrap();
            bytes
        };
        // The size, and all of it: black.
        assert_eq!(read(5), [b'S', 128, 0, 96, 0]);
        assert_eq!(read(9), [b'P', 0, 0, 0, 0, 128, 0, 96, 0]);
        assert!(read(128 * 96 * 3).iter().all(|&b| b == 0));
        // A point painted: its tile, with the point in it.
        screen.paint(70, 65, [1, 2, 3]);
        assert_eq!(read(9), [b'P', 64, 0, 64, 0, 64, 0, 32, 0]);
        let tile = read(64 * 32 * 3);
        assert_eq!(&tile[(64 + 6) * 3..(64 + 7) * 3], &[1, 2, 3]);
        assert_eq!(tile.iter().filter(|&&b| b != 0).count(), 3);
        // Turned off, and on again: nothing, and then all of it once more.
        screen.turn_off();
        assert_eq!(read(1), [b'N']);
        // What the watcher types is heard, a line at a time.
        (&ours).write_all(b"+KeyA -KeyA\nm3,4\n").unwrap();
        for _ in 0..100 {
            if heard.lock().unwrap().len() == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*heard.lock().unwrap(), ["+KeyA -KeyA", "m3,4"]);
        // It goes away, and the serving ends.
        ours.shutdown(std::net::Shutdown::Both).unwrap();
        serving.join().unwrap();
    }

    #[test]
    fn only_so_many_watch_at_once() {
        let places: Vec<Place> = std::iter::from_fn(Place::take).take(MOST_WATCHERS + 2).collect();
        assert_eq!(places.len(), MOST_WATCHERS);
        drop(places);
        assert!(Place::take().is_some());
    }
}
