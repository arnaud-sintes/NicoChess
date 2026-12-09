//! The debug report of a replay (`--replay <folder> --replay-report <out>`): a Markdown file that goes through a
//! recorded game step by step. Each step (a move the live program found, a move typed by hand, an undo, a move the
//! replay found that the game never had) shows the board as the live program had it, the board as the replayed
//! tracker has it (the squares where the two differ are marked) and the pictures the cameras gave at that moment.
//! To find out when and what went wrong, read the steps in order and stop at the first one where the board does not
//! match the pictures.
//!
//! Boards are SVG files, pictures are small JPEG files, both next to `report.md`, which refers to them with relative
//! paths: the folder can be zipped and sent, and any Markdown viewer (a browser, VS Code, GitHub) shows it.

use crate::fsutil::write_atomic;
use anyhow::{Context, Result};
use image::RgbImage;
use image::codecs::jpeg::JpegEncoder;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The width of the pictures in the report: enough to see the pieces, small enough to keep hundreds of steps light.
const PICTURE_WIDTH: u32 = 480;
/// The names of the three views: the two cameras and the height picture of a depth camera.
const VIEW_NAMES: [&str; 3] = ["camera 1", "camera 2", "depth (height picture)"];

/// The newest picture of a view, kept until a step shows it.
struct Latest {
    /// The number of the picture among those the report saw of its view: its file is named after it.
    number: u64,
    /// When it was given to the replay, in seconds of the game.
    t: f64,
    image: RgbImage,
}

pub struct DebugReport {
    dir: PathBuf,
    latest: [Option<Latest>; 3],
    counts: [u64; 3],
    saved: HashSet<(usize, u64)>,
    /// The position of the live game as the recording last said it.
    live_fen: String,
    /// The body of the report: the steps and the lines between them, in order.
    body: String,
    /// One line for each step, for the index at the top.
    index: Vec<String>,
    steps: usize,
    differing_steps: usize,
    /// Pictures the recorder left out, by view: how many and in how many places.
    left_out: [(u64, u64); 3],
}

impl DebugReport {
    /// A report that will be written into `dir` (made now).
    pub fn new(dir: &Path) -> Result<DebugReport> {
        std::fs::create_dir_all(dir.join("img")).with_context(|| format!("cannot make {}", dir.join("img").display()))?;
        Ok(DebugReport {
            dir: dir.to_path_buf(),
            latest: [None, None, None],
            counts: [0; 3],
            saved: HashSet::new(),
            live_fen: String::new(),
            body: String::new(),
            index: Vec::new(),
            steps: 0,
            differing_steps: 0,
            left_out: [(0, 0); 3],
        })
    }

    /// A picture was given to the tracker (as it saw it, turned and adjusted) at game time `t`.
    pub fn note_picture(&mut self, view: usize, t: f64, image: &RgbImage) {
        let Some(slot) = self.latest.get_mut(view) else { return };
        self.counts[view] += 1;
        *slot = Some(Latest { number: self.counts[view], t, image: image.clone() });
    }

    /// The live game is now in this position.
    pub fn set_live(&mut self, fen: &str) {
        self.live_fen = fen.to_string();
    }

    pub fn live(&self) -> &str {
        &self.live_fen
    }

    /// A line of the story that is not a step with a board: something the recording or the replay noted.
    pub fn line(&mut self, t: f64, text: &str) {
        let _ = writeln!(self.body, "- {}: {text}\n", clock_text(t));
    }

    /// The recorder left `count` pictures of a view out (a `gap` line): only the total is told, at the top.
    pub fn left_out(&mut self, view: usize, count: u64) {
        if let Some(entry) = self.left_out.get_mut(view) {
            entry.0 += count;
            entry.1 += 1;
        }
    }

    /// A step: `title` says what happened, `detail` adds to it, `replay_fen` is the position the replayed tracker has,
    /// `live_moves` the moves (UCI text) of the step, whose squares are tinted on the live board.
    pub fn step(&mut self, t: f64, title: &str, detail: &str, replay_fen: &str, live_moves: &[String]) -> Result<()> {
        self.steps += 1;
        let n = self.steps;
        let live_fen = self.live_fen.clone();
        let differing = differing_squares(&live_fen, replay_fen);
        if !differing.is_empty() {
            self.differing_steps += 1;
        }
        let moved = squares_of_moves(live_moves);
        let live_file = format!("img/b{n:04}-live.svg");
        let replay_file = format!("img/b{n:04}-replay.svg");
        write_atomic(&self.dir.join(&live_file), board_svg(&live_fen, &moved, &[]).as_bytes())?;
        write_atomic(&self.dir.join(&replay_file), board_svg(replay_fen, &[], &differing).as_bytes())?;

        let agreement = if differing.is_empty() {
            "the replay has the same position".to_string()
        } else {
            format!("the replay differs from the live game on {}", square_names(&differing))
        };
        let _ = writeln!(self.body, "<a id=\"s{n}\"></a>\n\n### Step {n}, {}: {title}\n", clock_text(t));
        if !detail.is_empty() {
            let _ = writeln!(self.body, "{detail}\n");
        }
        let _ = writeln!(
            self.body,
            "The live game is at {}. {}{}.\n",
            describe_position(&live_fen),
            agreement[..1].to_uppercase(),
            &agreement[1..]
        );

        // The table: the two boards, then the pictures that exist.
        let mut head = String::from("| Live game (as NicoChess had it) | Replay (tracker run again) |");
        let mut rule = String::from("|---|---|");
        let mut row = format!("| <img src=\"{live_file}\" width=\"260\"> | <img src=\"{replay_file}\" width=\"260\"> |");
        let mut times = Vec::new();
        for (view, latest) in self.latest.iter().enumerate() {
            let Some(picture) = latest.as_ref() else { continue };
            let file = format!("img/cam{view}-{:06}.jpg", picture.number);
            if self.saved.insert((view, picture.number)) {
                write_atomic(&self.dir.join(&file), &thumbnail(&picture.image)?)?;
            }
            let _ = write!(head, " {} |", VIEW_NAMES[view]);
            rule.push_str("---|");
            let _ = write!(row, " <img src=\"{file}\" width=\"300\"> |");
            times.push(format!("{} from {}", VIEW_NAMES[view], clock_text(picture.t)));
        }
        let _ = writeln!(self.body, "{head}\n{rule}\n{row}\n");
        if !times.is_empty() {
            let _ = writeln!(self.body, "Pictures: {}.\n", times.join("; "));
        }
        self.index.push(format!("- [Step {n}, {}: {title}](#s{n}): {agreement}", clock_text(t)));
        Ok(())
    }

    /// Writes `report.md`: the title, the replay's own report (`replay_text`), the index of the steps and the steps.
    pub fn finish(self, title: &str, replay_text: &str) -> Result<PathBuf> {
        let mut md = String::new();
        let _ = writeln!(md, "# Replay debug report: {title}\n");
        let _ = writeln!(
            md,
            "{} steps; at {} of them the replayed tracker's position differs from the live game's. Read the steps in order: the first \
             one where a board does not match the pictures is where to look. Boards are drawn from the positions the program \
             computed; the pictures are what the tracker was given (turned and adjusted), a few seconds of the game each.\n",
            self.steps, self.differing_steps
        );
        let lost: Vec<String> = self
            .left_out
            .iter()
            .enumerate()
            .filter(|(_, (count, _))| *count > 0)
            .map(|(view, (count, places))| format!("{}: {count} pictures in {places} places", VIEW_NAMES[view]))
            .collect();
        if !lost.is_empty() {
            let _ = writeln!(
                md,
                "**The recording is not complete.** The recorder left pictures out because the disk or the encoder fell behind ({}). \
                 The pictures of a step may be older than the step, and the replayed tracker could not be given what it had live.\n",
                lost.join("; ")
            );
        }
        let _ = writeln!(md, "## The replay's own report\n\n```text\n{}\n```\n", replay_text.trim_end());
        let _ = writeln!(md, "## Index\n\n{}\n", self.index.join("\n"));
        let _ = writeln!(md, "## Steps\n\n{}", self.body);
        let path = self.dir.join("report.md");
        write_atomic(&path, md.as_bytes())?;
        Ok(path)
    }
}

/// `m:ss.s` for a time in seconds.
fn clock_text(t: f64) -> String {
    let t = t.max(0.0);
    let minutes = (t / 60.0).floor();
    format!("{}:{:04.1}", minutes as u64, t - minutes * 60.0)
}

/// A small JPEG of a picture.
fn thumbnail(image: &RgbImage) -> Result<Vec<u8>> {
    let (w, h) = image.dimensions();
    let small = if w > PICTURE_WIDTH {
        let height = (u64::from(h) * u64::from(PICTURE_WIDTH) / u64::from(w)).max(1) as u32;
        image::imageops::resize(image, PICTURE_WIDTH, height, image::imageops::FilterType::Triangle)
    } else {
        image.clone()
    };
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 80).encode_image(&small).context("cannot encode a picture of the report")?;
    Ok(out)
}

/// The 64 squares of a position, `rank * 8 + file` (a1 is 0), each the letter of the piece or `.`.
fn cells(fen: &str) -> [char; 64] {
    let mut out = ['.'; 64];
    let placement = fen.split(' ').next().unwrap_or("");
    for (row, line) in placement.split('/').take(8).enumerate() {
        let rank = 7 - row;
        let mut file = 0usize;
        for c in line.chars() {
            if let Some(n) = c.to_digit(10) {
                file += n as usize;
            } else if file < 8 {
                out[rank * 8 + file] = c;
                file += 1;
            }
        }
    }
    out
}

/// The squares where two positions have a different piece (or none).
pub fn differing_squares(a: &str, b: &str) -> Vec<usize> {
    let (a, b) = (cells(a), cells(b));
    (0..64).filter(|&i| a[i] != b[i]).collect()
}

fn square_name(square: usize) -> String {
    format!("{}{}", (b'a' + (square % 8) as u8) as char, square / 8 + 1)
}

fn square_names(squares: &[usize]) -> String {
    squares.iter().map(|&s| square_name(s)).collect::<Vec<_>>().join(" ")
}

/// The squares named by moves in UCI text (`e2e4`, `e7e8q`): from and to of each.
fn squares_of_moves(moves: &[String]) -> Vec<usize> {
    let square = |text: &str| -> Option<usize> {
        let b = text.as_bytes();
        (b.len() >= 2 && (b'a'..=b'h').contains(&b[0]) && (b'1'..=b'8').contains(&b[1]))
            .then(|| usize::from(b[1] - b'1') * 8 + usize::from(b[0] - b'a'))
    };
    moves.iter().flat_map(|m| [m.get(0..2), m.get(2..4)]).filter_map(|t| t.and_then(square)).collect()
}

/// "move 12, white to play" from the fields of a FEN.
fn describe_position(fen: &str) -> String {
    let fields: Vec<&str> = fen.split(' ').collect();
    let side = match fields.get(1) {
        Some(&"w") => "white",
        Some(&"b") => "black",
        _ => return fen.to_string(),
    };
    let number = fields.get(5).copied().unwrap_or("?");
    format!("move {number}, {side} to play (`{fen}`)")
}

/// A board as an SVG picture. `moved` squares are tinted yellow (the move of the step), `marked` squares red (where this board
/// differs from the other one).
pub fn board_svg(fen: &str, moved: &[usize], marked: &[usize]) -> String {
    const SQUARE: usize = 40;
    const MARGIN: usize = 16;
    let size = MARGIN + 8 * SQUARE;
    let board = cells(fen);
    let mut svg = String::new();
    let _ = write!(svg, "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {size} {size}\" width=\"{size}\" height=\"{size}\">");
    let _ = write!(svg, "<rect width=\"{size}\" height=\"{size}\" fill=\"#ffffff\"/>");
    for rank in 0..8usize {
        for file in 0..8usize {
            let square = rank * 8 + file;
            let x = MARGIN + file * SQUARE;
            let y = (7 - rank) * SQUARE;
            let light = (rank + file) % 2 == 1;
            let fill = match (moved.contains(&square), light) {
                (true, true) => "#f7ec74",
                (true, false) => "#dac431",
                (false, true) => "#f0d9b5",
                (false, false) => "#b58863",
            };
            let _ = write!(svg, "<rect x=\"{x}\" y=\"{y}\" width=\"{SQUARE}\" height=\"{SQUARE}\" fill=\"{fill}\"/>");
            if marked.contains(&square) {
                let _ = write!(
                    svg,
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#e03030\" fill-opacity=\"0.30\" stroke=\"#d00000\" stroke-width=\"3\"/>",
                    x + 1,
                    y + 1,
                    SQUARE - 2,
                    SQUARE - 2
                );
            }
            if let Some((glyph, white)) = glyph_of(board[square]) {
                // The solid glyph for both colours, filled white or black with an outline: it reads the same everywhere.
                let (fill, stroke) = if white { ("#ffffff", "#000000") } else { ("#000000", "#000000") };
                let _ = write!(
                    svg,
                    "<text x=\"{}\" y=\"{}\" font-size=\"32\" text-anchor=\"middle\" font-family=\"'Segoe UI Symbol','DejaVu Sans','Arial Unicode MS',sans-serif\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"1\">{glyph}&#xFE0E;</text>",
                    x + SQUARE / 2,
                    y + SQUARE - 9
                );
            }
        }
    }
    for i in 0..8usize {
        let _ = write!(
            svg,
            "<text x=\"{}\" y=\"{}\" font-size=\"11\" text-anchor=\"middle\" font-family=\"sans-serif\" fill=\"#444\">{}</text>",
            MARGIN + i * SQUARE + SQUARE / 2,
            size - 3,
            (b'a' + i as u8) as char
        );
        let _ = write!(
            svg,
            "<text x=\"{}\" y=\"{}\" font-size=\"11\" text-anchor=\"middle\" font-family=\"sans-serif\" fill=\"#444\">{}</text>",
            MARGIN / 2,
            (7 - i) * SQUARE + SQUARE / 2 + 4,
            i + 1
        );
    }
    svg.push_str("</svg>");
    svg
}

/// The chess symbol of a piece letter and whether it is white.
fn glyph_of(piece: char) -> Option<(&'static str, bool)> {
    let white = piece.is_ascii_uppercase();
    let glyph = match piece.to_ascii_lowercase() {
        'k' => "&#x265A;",
        'q' => "&#x265B;",
        'r' => "&#x265C;",
        'b' => "&#x265D;",
        'n' => "&#x265E;",
        'p' => "&#x265F;",
        _ => return None,
    };
    Some((glyph, white))
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
    const AFTER_E4: &str = "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1";

    #[test]
    fn positions_differ_on_exactly_the_squares_that_changed() {
        assert!(differing_squares(START, START).is_empty());
        assert_eq!(square_names(&differing_squares(START, AFTER_E4)), "e2 e4");
    }

    #[test]
    fn squares_of_a_move_are_read_from_its_uci_text() {
        let squares = squares_of_moves(&["e2e4".to_string(), "e7e8q".to_string(), "zz".to_string()]);
        assert_eq!(square_names(&squares), "e2 e4 e7 e8");
    }

    #[test]
    fn the_board_has_a_piece_glyph_for_each_piece_and_marks_what_it_is_told_to() {
        let svg = board_svg(START, &[12, 28], &[28]);
        assert_eq!(svg.matches("&#xFE0E;").count(), 32);
        assert!(svg.contains("#e03030"), "the differing square is marked");
        assert!(svg.starts_with("<svg") && svg.ends_with("</svg>"));
    }

    #[test]
    fn times_and_positions_are_told_in_words() {
        assert_eq!(clock_text(75.25), "1:15.2");
        assert!(describe_position(AFTER_E4).starts_with("move 1, black to play"));
    }

    #[test]
    fn a_report_names_its_steps_and_writes_each_picture_once() {
        let dir = std::env::temp_dir().join(format!("nicochess-debugreport-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut report = DebugReport::new(&dir).unwrap();
        report.note_picture(0, 1.0, &RgbImage::new(64, 48));
        report.set_live(AFTER_E4);
        report.step(2.0, "live found e4", "", START, &["e2e4".to_string()]).unwrap();
        report.step(3.0, "typed by hand: e4", "", AFTER_E4, &[]).unwrap();
        report.line(4.0, "the game is over");
        let path = report.finish("test", "the replay's text").unwrap();
        let md = std::fs::read_to_string(path).unwrap();
        assert!(md.contains("2 steps; at 1 of them"), "{md}");
        assert!(md.contains("the replay differs from the live game on e2 e4"));
        assert!(md.contains("the replay has the same position"));
        assert_eq!(md.matches("img/cam0-000001.jpg").count(), 2, "both steps show the same picture");
        assert!(dir.join("img/cam0-000001.jpg").is_file());
        assert!(dir.join("img/b0002-replay.svg").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
