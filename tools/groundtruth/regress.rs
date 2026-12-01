//! The regression table: every recording that has a truth, run through the tracker FREE (never put back on the live
//! game, see `replay::replay_folder_free`), and judged against the game as the truth says it was played.
//!
//! `regress [--ffmpeg <ffmpeg.exe>] [--jobs 3] [--only 13-24-09,13-28-31] [--json out.json] [--thin] [--all]`
//! `        [--recordings <dir>] [--truth <dir>] [--games <dir>]`
//!
//! The recordings of 2026-11-30 are listed in `CASES`: seven with a truth read from the pictures by two readers
//! (`truth/2026-11-30_<name>.truth.json`), the control (`13-14-24`, a full game without error, whose saved game is its
//! truth) and two that are only run for information (their truth is the saved game, which is known to be wrong in places).
//!
//! What is measured, per recording, from the plies the free run recorded (each ply of a detection is a position):
//!
//! - `followed`: the highest ply of the truth whose position the tracker reached, in order;
//! - `off`: plies of the tracker that lead to a position the truth never had. Plies played together between two still
//!   pictures (a keyframe of the readers) are in an order that no picture shows, so a position in the middle of such a
//!   group counts as on the truth if some subset of the group's plies leads to it;
//! - `first off`: the first such ply, with the time of its detection;
//! - `final`: whether the tracker ended in the truth's last position (not for a game with a swapped piece, whose truth
//!   cannot be written as a legal game after the swap);
//! - `swap`: for a game where a piece was swapped (`P:` plies in the truth), the plies the tracker recorded after the
//!   swap, which should be none (the tracker cannot follow it, and should not invent anything instead).
//!
//! A recording with video needs ffmpeg (`--ffmpeg`).

use anyhow::{Context, Result, bail};
use nicochess::game::{fen_of, parse_fen};
use nicochess::replay::{Feed, TrackerOverrides, replay_folder_free};
use serde_json::{Value, json};
use shakmaty::uci::UciMove;
use shakmaty::{Chess, Position};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Judged: the truth was read from the pictures, or it is the control.
    Judged,
    /// Only run, for information.
    Info,
}

struct Case {
    name: &'static str,
    kind: Kind,
    /// `Truth(file)`: a truth file of the readers; `Saved(id)`: the saved game of the live program.
    truth: Source,
}

enum Source {
    Truth(&'static str),
    Saved(&'static str),
}

const CASES: &[Case] = &[
    Case { name: "13-14-24", kind: Kind::Judged, truth: Source::Saved("20261130T121424") },
    Case { name: "13-06-30", kind: Kind::Judged, truth: Source::Truth("2026-11-30_13-06-30.truth.json") },
    Case { name: "13-24-09", kind: Kind::Judged, truth: Source::Truth("2026-11-30_13-24-09.truth.json") },
    // These two were set up by mistake with the white knight and bishop swapped on f1 and g1 (the players confirmed it). A
    // game with a swapped piece cannot be followed from colours alone, so they are not a fair test of the tracker: they are
    // only run to see that it does not invent moves (the column "after swap" should stay low).
    Case { name: "13-03-13", kind: Kind::Info, truth: Source::Truth("2026-11-30_13-03-13.truth.json") },
    Case { name: "13-01-23", kind: Kind::Info, truth: Source::Truth("2026-11-30_13-01-23.truth.json") },
    Case { name: "13-28-31", kind: Kind::Judged, truth: Source::Truth("2026-11-30_13-28-31.truth.json") },
    Case { name: "13-30-13", kind: Kind::Judged, truth: Source::Truth("2026-11-30_13-30-13.truth.json") },
    Case { name: "13-27-51", kind: Kind::Judged, truth: Source::Truth("2026-11-30_13-27-51.truth.json") },
    Case { name: "13-08-55", kind: Kind::Info, truth: Source::Saved("20261130T120855") },
    Case { name: "13-21-37", kind: Kind::Info, truth: Source::Saved("20261130T122137") },
];

/// A JSON file written by a script: a byte order mark at the start is skipped.
fn read_json(path: &Path) -> Result<Value> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    serde_json::from_slice(bytes).with_context(|| format!("{} is not JSON", path.display()))
}

/// The position without the move counters: what makes two positions the same one.
fn key(fen: &str) -> String {
    fen.split(' ').take(4).collect::<Vec<_>>().join(" ")
}

fn placement(fen: &str) -> &str {
    fen.split(' ').next().unwrap_or("")
}

/// One ply of the truth.
struct TruthPly {
    uci: String,
    /// The picture (or the group of pictures) that shows it: plies of one group are in an order that no picture shows.
    group: String,
}

struct Truth {
    start_fen: String,
    plies: Vec<TruthPly>,
    /// The time of the first physical (illegal) ply, if a piece was swapped.
    swap_time: Option<f64>,
}

fn load_truth(case: &Case, truth_dir: &Path, games_dir: &Path) -> Result<Truth> {
    match &case.truth {
        Source::Truth(file) => {
            let v = read_json(&truth_dir.join(file))?;
            let start_fen = v["start_fen"].as_str().context("the truth has no start_fen")?.to_string();
            let mut plies = Vec::new();
            let mut swap_time = None;
            for m in v["moves"].as_array().context("the truth has no moves")? {
                let uci = m["uci"].as_str().context("a move of the truth has no uci")?.to_string();
                let time = m["time"].as_f64().unwrap_or(0.0);
                if uci.starts_with("P:") {
                    swap_time = Some(time);
                    break;
                }
                plies.push(TruthPly { uci, group: m["kf"].as_str().unwrap_or("").to_string() });
            }
            Ok(Truth { start_fen, plies, swap_time })
        }
        Source::Saved(id) => {
            let v = read_json(&games_dir.join(format!("{id}.json")))?;
            // A game from the standard position may have no start position written.
            let start_fen = v["start_fen"].as_str().unwrap_or("rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1").to_string();
            let plies = v["moves"]
                .as_array()
                .context("the saved game has no moves")?
                .iter()
                .enumerate()
                .map(|(i, m)| TruthPly { uci: m["uci"].as_str().unwrap_or("").to_string(), group: format!("p{i}") })
                .collect();
            Ok(Truth { start_fen, plies, swap_time: None })
        }
    }
}

fn play(pos: &Chess, uci: &str) -> Option<Chess> {
    let mv = uci.parse::<UciMove>().ok()?.to_move(pos).ok()?;
    let mut next = pos.clone();
    next.play_unchecked(mv);
    Some(next)
}

/// The same board with the other side to move and no en passant square: to play a ply of a group whose order is not
/// known, whoever made it.
fn forced_turn(pos: &Chess, uci: &str) -> Option<Chess> {
    let fen = fen_of(pos);
    let parts: Vec<&str> = fen.split(' ').collect();
    let from = &uci[0..2];
    let board = parts.first()?;
    // The colour of the piece on the square it leaves.
    let color = piece_color(board, from)?;
    let forced = format!("{} {} {} - 0 1", parts[0], color, parts.get(2).copied().unwrap_or("-"));
    let forced_pos = parse_fen(&forced).ok()?;
    play(&forced_pos, uci)
}

/// 'w' or 'b' for the piece standing on `square` ("e4") of a FEN board, if any.
fn piece_color(board: &str, square: &str) -> Option<char> {
    let file = (square.as_bytes()[0] - b'a') as usize;
    let rank = (square.as_bytes()[1] - b'1') as usize;
    let row = board.split('/').nth(7 - rank)?;
    let mut x = 0usize;
    for c in row.chars() {
        if let Some(n) = c.to_digit(10) {
            x += n as usize;
        } else {
            if x == file {
                return Some(if c.is_ascii_uppercase() { 'w' } else { 'b' });
            }
            x += 1;
        }
    }
    None
}

/// What one case gave.
struct Outcome {
    name: &'static str,
    kind: Kind,
    truth_plies: usize,
    tracker_plies: usize,
    followed: usize,
    off: usize,
    first_off: Option<(usize, String, f64)>,
    /// Every ply of the tracker that is off the truth: (its number, uci, time).
    off_list: Vec<(usize, String, f64)>,
    final_ok: Option<bool>,
    swap_after: Option<usize>,
    seconds: f64,
    error: Option<String>,
}

fn judge(case: &Case, truth: &Truth, report: &nicochess::replay::Report, seconds: f64) -> Result<Outcome> {
    let start = parse_fen(&truth.start_fen)?;
    // The positions of the truth after each ply.
    let mut chain: Vec<Chess> = vec![start];
    for (i, p) in truth.plies.iter().enumerate() {
        let next = play(&chain[i], &p.uci).with_context(|| format!("ply {} of the truth, {}, is not legal", i + 1, p.uci))?;
        chain.push(next);
    }
    let n = truth.plies.len();
    let keys: Vec<String> = chain.iter().map(|p| key(&fen_of(p))).collect();
    let mut index: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, k) in keys.iter().enumerate() {
        index.entry(k.as_str()).or_default().push(i);
    }
    // The ends of the groups of plies that one picture shows.
    let mut boundaries = vec![0usize];
    for i in 1..=n {
        if i == n || truth.plies[i].group != truth.plies[i - 1].group {
            boundaries.push(i);
        }
    }

    // The tracker's plies, each with the position it leads to.
    struct TPly {
        t: f64,
        uci: String,
        key: String,
        placement: String,
        /// The detection (burst of plies found at once) it belongs to, and where that burst ends.
        burst: usize,
        burst_end_key: String,
    }
    let mut tplies: Vec<TPly> = Vec::new();
    for (burst, d) in report.detections.iter().enumerate() {
        let Ok(mut pos) = parse_fen(&d.before) else { continue };
        let first = tplies.len();
        for u in &d.uci {
            let Some(next) = play(&pos, u) else { break };
            let fen = fen_of(&next);
            tplies.push(TPly {
                t: d.t,
                uci: u.clone(),
                key: key(&fen),
                placement: placement(&fen).to_string(),
                burst,
                burst_end_key: String::new(),
            });
            pos = next;
        }
        let end = tplies.last().filter(|_| tplies.len() > first).map(|p| p.key.clone()).unwrap_or_default();
        for p in &mut tplies[first..] {
            p.burst_end_key = end.clone();
        }
    }

    let mut cursor = 0usize;
    let mut off = 0usize;
    let mut first_off = None;
    let mut off_list: Vec<(usize, String, f64)> = Vec::new();
    let mut swap_after = truth.swap_time.map(|_| 0usize);
    // Where the cursor was when the burst that is being judged began.
    let (mut current_burst, mut burst_cursor) = (usize::MAX, 0usize);
    for (i, p) in tplies.iter().enumerate() {
        if p.burst != current_burst {
            current_burst = p.burst;
            burst_cursor = cursor;
        }
        if let (Some(after), Some(swap)) = (swap_after.as_mut(), truth.swap_time)
            && p.t >= swap - 1.0
        {
            *after += 1;
        }
        // On the truth, in order: the position of a later ply; or one already passed (the tracker went back).
        if let Some(found) = index.get(p.key.as_str()) {
            if let Some(&later) = found.iter().find(|&&j| j > cursor) {
                cursor = later;
            }
            continue;
        }
        // In the middle of a group: some subset of its plies leads here.
        let group_start = *boundaries.iter().rev().find(|&&b| b <= cursor).unwrap_or(&0);
        let group_end = boundaries.iter().copied().find(|&b| b > group_start).unwrap_or(n);
        if in_group(&chain[group_start], truth, group_start, group_end, &p.placement) {
            continue;
        }
        // A burst found at once between two still pictures is in an order that no picture shows, and it may run over several
        // groups of the truth (the readers saw pictures where the tracker saw one): when it ends on a position of the truth,
        // a position in the middle of it is on the truth if some subset of the truth's plies between where the burst began
        // and where it ends leads to it.
        if let Some(&end) = index.get(p.burst_end_key.as_str()).and_then(|found| found.iter().find(|&&j| j > burst_cursor)) {
            let start = *boundaries.iter().rev().find(|&&b| b <= burst_cursor).unwrap_or(&0);
            if in_group(&chain[start], truth, start, end, &p.placement) {
                continue;
            }
        }
        off += 1;
        off_list.push((i + 1, p.uci.clone(), p.t));
        if first_off.is_none() {
            first_off = Some((i + 1, p.uci.clone(), p.t));
        }
    }
    let final_key = tplies.last().map_or_else(|| keys[0].clone(), |p| p.key.clone());
    Ok(Outcome {
        name: case.name,
        kind: case.kind,
        truth_plies: n,
        tracker_plies: tplies.len(),
        followed: cursor,
        off,
        first_off,
        off_list,
        final_ok: truth.swap_time.is_none().then(|| final_key == keys[n]),
        swap_after,
        seconds,
        error: None,
    })
}

/// Whether the board `placement` is what some subset of the plies `from..to` of the truth gives when played from `base`.
fn in_group(base: &Chess, truth: &Truth, from: usize, to: usize, placement_wanted: &str) -> bool {
    let m = to - from;
    if m == 0 || m > 14 {
        return false;
    }
    for mask in 0u32..(1u32 << m) {
        let mut pos = base.clone();
        for b in 0..m {
            if mask & (1 << b) != 0 {
                let uci = &truth.plies[from + b].uci;
                match forced_turn(&pos, uci) {
                    Some(next) => pos = next,
                    None => continue,
                }
            }
        }
        if placement(&fen_of(&pos)) == placement_wanted {
            return true;
        }
    }
    false
}

fn run_case(case: &Case, recordings: &Path, truth_dir: &Path, games_dir: &Path, feed: Feed, overrides: &TrackerOverrides) -> Outcome {
    let blank = |error: String| Outcome {
        name: case.name,
        kind: case.kind,
        truth_plies: 0,
        tracker_plies: 0,
        followed: 0,
        off: 0,
        first_off: None,
        off_list: Vec::new(),
        final_ok: None,
        swap_after: None,
        seconds: 0.0,
        error: Some(error),
    };
    let truth = match load_truth(case, truth_dir, games_dir) {
        Ok(t) => t,
        Err(e) => return blank(format!("{e:#}")),
    };
    let folder = recordings.join(format!("2026-11-30_{}", case.name));
    let started = Instant::now();
    let report = match replay_folder_free(&folder, overrides, false, feed) {
        Ok(r) => r,
        Err(e) => return blank(format!("{e:#}")),
    };
    let seconds = started.elapsed().as_secs_f64();
    match judge(case, &truth, &report, seconds) {
        Ok(o) => o,
        Err(e) => blank(format!("{e:#}")),
    }
}

fn main() -> Result<()> {
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let base = PathBuf::from(&local).join("NicoChess");
    let mut args = std::env::args().skip(1);
    let usage = "usage: regress [--ffmpeg <path>] [--jobs N] [--only a,b] [--json out.json] [--thin] [--all] [--recordings dir] [--truth dir] [--games dir]";
    let (mut recordings, mut truth_dir, mut games_dir) =
        (base.join("recordings"), base.join("recordings").join("truth"), base.join("games"));
    let (mut jobs, mut only, mut json_out, mut thin, mut all) = (3usize, None::<Vec<String>>, None::<PathBuf>, false, false);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--ffmpeg" => nicochess::video::set_explicit(PathBuf::from(args.next().context("--ffmpeg needs a path")?)),
            "--jobs" => jobs = args.next().context("--jobs needs a number")?.parse()?,
            "--only" => only = Some(args.next().context("--only needs names")?.split(',').map(str::to_string).collect()),
            "--json" => json_out = Some(PathBuf::from(args.next().context("--json needs a file")?)),
            "--thin" => thin = true,
            "--all" => all = true,
            "--recordings" => recordings = PathBuf::from(args.next().context("--recordings needs a folder")?),
            "--truth" => truth_dir = PathBuf::from(args.next().context("--truth needs a folder")?),
            "--games" => games_dir = PathBuf::from(args.next().context("--games needs a folder")?),
            other => bail!("unknown option {other}\n{usage}"),
        }
    }
    let feed = if all { Feed::EveryPicture } else { Feed::AsLive };
    let overrides = TrackerOverrides { thin, ..TrackerOverrides::default() };
    let cases: Vec<&Case> = CASES.iter().filter(|c| only.as_ref().is_none_or(|o| o.iter().any(|n| n == c.name))).collect();
    let queue = Mutex::new(cases.iter().enumerate().collect::<Vec<_>>());
    let results: Mutex<Vec<(usize, Outcome)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..jobs.max(1) {
            scope.spawn(|| {
                loop {
                    let Some((i, case)) = queue.lock().unwrap().pop() else { break };
                    let outcome = run_case(case, &recordings, &truth_dir, &games_dir, feed, &overrides);
                    eprintln!("done {} in {:.0} s", case.name, outcome.seconds);
                    results.lock().unwrap().push((i, outcome));
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by_key(|(i, _)| *i);

    println!(
        "{:<9} {:<7} {:>6} {:>8} {:>9} {:>5}  {:<26} {:<6} {:<9} {:>5}",
        "game", "kind", "truth", "tracker", "followed", "off", "first off", "final", "after swap", "secs"
    );
    let mut rows = Vec::new();
    for (_, o) in &results {
        if let Some(error) = &o.error {
            println!("{:<9} ERROR {error}", o.name);
            continue;
        }
        let first = o.first_off.as_ref().map_or("-".to_string(), |(i, u, t)| format!("#{i} {u} at {t:.1}s"));
        let final_ok = o.final_ok.map_or("-", |b| if b { "yes" } else { "no" });
        let swap = o.swap_after.map_or("-".to_string(), |n| n.to_string());
        let kind = if o.kind == Kind::Judged { "judged" } else { "info" };
        println!(
            "{:<9} {:<7} {:>6} {:>8} {:>9} {:>5}  {:<26} {:<6} {:<9} {:>5.0}",
            o.name,
            kind,
            o.truth_plies,
            o.tracker_plies,
            format!("{}/{}", o.followed, o.truth_plies),
            o.off,
            first,
            final_ok,
            swap,
            o.seconds
        );
        rows.push(json!({
            "game": o.name, "kind": kind, "truth_plies": o.truth_plies, "tracker_plies": o.tracker_plies, "followed": o.followed,
            "off": o.off, "first_off": o.first_off.as_ref().map(|(i, u, t)| json!({"ply": i, "uci": u, "t": t})),
            "off_list": o.off_list.iter().map(|(i, u, t)| json!({"ply": i, "uci": u, "t": t})).collect::<Vec<_>>(),
            "final_ok": o.final_ok, "swap_after": o.swap_after, "seconds": o.seconds,
        }));
    }
    if let Some(path) = json_out {
        std::fs::write(&path, serde_json::to_string_pretty(&rows)?).with_context(|| format!("cannot write {}", path.display()))?;
    }
    Ok(())
}
