//! The File View's search language and the largest-files query.
//!
//! Space = AND, `|` = OR, leading `!` = not, quotes keep spaces. `*` and `?` are wildcards; a term without them matches anywhere. A term with a
//! backslash looks at the full path, any other at the name. `>100m`, `a>=1g` (allocated), `=0`, `>2026/01/31`, `<=today-7` test sizes and dates.
use crate::export::{days_from_civil, now, utc_offset};
use crate::index::{Index, NONE};
use crate::stats::ext_key;
use std::cmp::Ordering;
use std::ops::Range;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort { Name, Folder, Size, Alloc, Modified }

const STAR: u16 = b'*' as u16;
const ANY: u16 = b'?' as u16;
const BACKSLASH: u16 = b'\\' as u16;

/// Text to look for, lower-cased.
#[derive(Debug, PartialEq)]
enum Pattern { Contains(Vec<u16>), Starts(Vec<u16>), Ends(Vec<u16>), Glob(Vec<u16>), NoExtension }

/// Numbers are kept as inclusive ranges: every comparison becomes the same two tests. In order of cost.
#[derive(Debug, PartialEq)]
enum Test { Size(u64, u64), Alloc(u64, u64), Time(u64, u64), Name(Pattern), Path(Pattern) }

#[derive(Debug, PartialEq)]
struct Term { not: bool, test: Test }

/// All groups must hold; a group holds when one of its terms does.
type Groups = Vec<Vec<Term>>;

#[derive(Debug, Default)]
pub struct Filter { include: Groups, exclude: Groups }

impl Filter {
    /// `include` / `exclude` as typed; empty = no restriction. Err: what is wrong with the text, for the user.
    pub fn parse(include: &str, exclude: &str) -> Result<Self, String> { Ok(Self { include: groups(include)?, exclude: groups(exclude)? }) }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool { self.include.is_empty() && self.exclude.is_empty() }

    #[cfg(test)]
    pub fn matches(&self, index: &Index, node: u32) -> bool { self.matches_at(index, node, &mut Paths::new(index)) }

    /// `matches` for many nodes in a row: `paths` keeps the folder path between them.
    #[inline]
    pub fn matches_at(&self, index: &Index, node: u32, paths: &mut Paths) -> bool {
        let mut all = |g: &Groups| g.iter().all(|terms| terms.iter().any(|t| t.test.holds(index, node, paths) != t.not));
        all(&self.include) && (self.exclude.is_empty() || !all(&self.exclude))
    }
}

impl Test {
    fn cost(&self) -> u8 { match self { Test::Name(_) => 1, Test::Path(_) => 2, _ => 0 } }

    #[inline]
    fn holds(&self, index: &Index, i: u32, paths: &mut Paths) -> bool {
        let n = &index.nodes[i as usize];
        let within = |v: u64, lo: u64, hi: u64| v >= lo && v <= hi;
        match self {
            Test::Size(lo, hi) => within(n.size, *lo, *hi),
            Test::Alloc(lo, hi) => within(n.alloc, *lo, *hi),
            Test::Time(lo, hi) => within(n.mtime as u64, *lo, *hi),
            Test::Name(p) => p.matches(index.names.get(n.name, n.name_len)),
            Test::Path(p) => paths.with(index, i, |path| p.matches(path)),
        }
    }
}

impl Pattern {
    fn new(text: &str) -> Self {
        let mut p: Vec<u16> = text.encode_utf16().map(fold).collect();
        p.dedup_by(|a, b| *a == STAR && *b == STAR);
        if p == [STAR, b'.' as u16] { return Self::NoExtension; }
        let stars = p.iter().filter(|&&c| c == STAR).count();
        let (first, last) = (p.first() == Some(&STAR), p.last() == Some(&STAR));
        match (p.contains(&ANY), stars) {
            (false, 0) => Self::Contains(p),
            (false, 1) if first => Self::Ends(p.split_off(1)),
            (false, 1) if last => { p.pop(); Self::Starts(p) }
            (false, 2) if first && last => { p.pop(); Self::Contains(p.split_off(1)) }
            _ => Self::Glob(p),
        }
    }

    #[inline]
    fn matches(&self, s: &[u16]) -> bool {
        let same = |s: &[u16], p: &[u16]| s.iter().zip(p).all(|(&a, &b)| fold(a) == b);
        match self {
            Self::Contains(p) => contains(s, p),
            Self::Starts(p) => s.len() >= p.len() && same(&s[..p.len()], p),
            Self::Ends(p) => s.len() >= p.len() && same(&s[s.len() - p.len()..], p),
            Self::Glob(p) => glob(s, p),
            Self::NoExtension => ext_key(s)[0] == 0,
        }
    }
}

#[inline]
fn contains(s: &[u16], p: &[u16]) -> bool {
    let Some((&first, rest)) = p.split_first() else { return true };
    if s.len() < p.len() { return false; }
    s[..=s.len() - p.len()].iter().enumerate().any(|(i, &c)| fold(c) == first && s[i + 1..].iter().zip(rest).all(|(&a, &b)| fold(a) == b))
}

/// `*` and `?` anywhere: on a mismatch the last star swallows one more character.
fn glob(s: &[u16], p: &[u16]) -> bool {
    let (mut i, mut j, mut star) = (0, 0, None);
    while i < s.len() {
        match p.get(j) {
            Some(&STAR) => { star = Some((i, j)); j += 1; }
            Some(&c) if c == ANY || c == fold(s[i]) => { i += 1; j += 1; }
            _ => {
                let Some((si, sj)) = star else { return false };
                star = Some((si + 1, sj));
                (i, j) = (si + 1, sj + 1);
            }
        }
    }
    p[j..].iter().all(|&c| c == STAR)
}

/// Lower case for one UTF-16 unit. ASCII without a table: nearly every name is only that.
#[inline(always)]
pub fn fold(c: u16) -> u16 {
    static LOWER: LazyLock<Vec<u16>> = LazyLock::new(|| (0..=u16::MAX).map(|c| {
        let mut low = char::from_u32(c as u32).map(char::to_lowercase).into_iter().flatten();
        match (low.next(), low.next()) { (Some(l), None) => u16::try_from(l as u32).unwrap_or(c), _ => c }
    }).collect());
    if c < 128 { if c.wrapping_sub(b'A' as u16) < 26 { c + 32 } else { c } } else { LOWER[c as usize] }
}

fn groups(text: &str) -> Result<Groups, String> {
    let mut out: Groups = vec![];
    let mut chars = text.trim().chars().peekable();
    while chars.peek().is_some() {
        let mut group = vec![];
        loop {
            let (mut word, mut open, mut quoted) = (String::new(), false, false);
            let not = chars.next_if_eq(&'!').is_some();
            let starts_quoted = chars.peek() == Some(&'"');
            while let Some(c) = chars.next_if(|&c| open || !(c.is_whitespace() || c == '|')) {
                if c == '"' { open = !open; quoted = true; } else { word.push(c); }
            }
            if open { return Err("The closing quote is missing.".into()); }
            if word.is_empty() {
                return Err(if not { "Write what to leave out right after the \"!\"." } else if quoted { "There is nothing between the quotes." } else { "\"|\" needs a word on both sides, without spaces." }.into());
            }
            let test = match (!starts_quoted).then(|| comparison(&word)).flatten() {
                Some(t) => t?,
                None if word.contains('\\') => Test::Path(Pattern::new(&word)),
                None => Test::Name(Pattern::new(&word)),
            };
            group.push(Term { not, test });
            if chars.next_if_eq(&'|').is_none() { break; }
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        group.sort_by_key(|t| t.test.cost());
        out.push(group);
    }
    // the cheapest groups first; one is as expensive as its last term
    out.sort_by_key(|g| g.last().map_or(0, |t| t.test.cost()));
    Ok(out)
}

/// `>100m`, `a>=1g`, `=0`, `>2026/01/31`, `<=today-7`. None: not a comparison.
fn comparison(word: &str) -> Option<Result<Test, String>> {
    let is_op = |c: char| matches!(c, '<' | '>' | '=');
    let (alloc, rest) = match word.strip_prefix(['a', 'A']) { Some(r) if r.starts_with(is_op) => (true, r), _ => (false, word) };
    if !rest.starts_with(is_op) { return None; }
    let value = rest.trim_start_matches(is_op);
    let op = &rest[..rest.len() - value.len()];
    // the value covers from..to: a number is one byte wide, a date a whole day
    let (from, to, make): (u64, u64, fn(u64, u64) -> Test) = match (size(value), day(value)) {
        (Some((from, to)), _) => (from, to, if alloc { Test::Alloc } else { Test::Size }),
        (None, Some(day)) if !alloc => (day_start(day), day_start(day + 1), Test::Time),
        _ if value.is_empty() => return Some(Err(format!("Write a size or a date after \"{op}\", such as {op}100m or {op}2026/01/31."))),
        _ => return Some(Err(format!("\"{value}\" is not a size (such as 100m or 1.5g) or a date (2026/01/31, today-7)."))),
    };
    let none = (1, 0);
    let (lo, hi) = match op {
        ">" => (to, u64::MAX),
        ">=" | "=>" => (from, u64::MAX),
        "<" => from.checked_sub(1).map_or(none, |hi| (0, hi)),
        "<=" | "=<" => to.checked_sub(1).map_or(none, |hi| (0, hi)),
        "=" | "==" => to.checked_sub(1).map_or(none, |hi| (from, hi)),
        _ => return Some(Err(format!("\"{op}\" is not a comparison. Use >, >=, <, <= or =."))),
    };
    Some(Ok(make(lo, hi)))
}

/// `100m`, `1.5gb`, `0`: the smallest whole number of bytes at or above it, and the first one above it.
fn size(text: &str) -> Option<(u64, u64)> {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let shift = match text[digits.len()..].to_ascii_lowercase().as_str() { "" | "b" => 0, "k" | "kb" => 10, "m" | "mb" => 20, "g" | "gb" => 30, "t" | "tb" => 40, _ => return None };
    if !digits.starts_with(|c: char| c.is_ascii_digit()) || !digits.chars().all(|c| c.is_ascii_digit() || c == '.') { return None; }
    if let Ok(n) = digits.parse::<u64>() { let n = n.saturating_mul(1 << shift); return Some((n, n.saturating_add(1))); }
    let n = digits.parse::<f64>().ok()? * (1u64 << shift) as f64;
    Some((n.ceil() as u64, (n.floor() as u64).saturating_add(1)))
}

/// `2026/01/31`, `today`, `today-7` as a day number since 1970, in local time.
fn day(text: &str) -> Option<i64> {
    let low = text.to_ascii_lowercase();
    if let Some(back) = low.strip_prefix("today") {
        let today = (now() + utc_offset(now())).div_euclid(86400);
        return if back.is_empty() { Some(today) } else { Some(today - back.strip_prefix('-')?.parse::<u32>().ok()? as i64) };
    }
    let mut parts = low.split(['/', '-']).map(|p| p.parse::<u32>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    let valid = parts.next().is_none() && (1601..=9999).contains(&y) && (1..=12).contains(&m) && d >= 1;
    let number = valid.then(|| days_from_civil(y as i64, m as i64, d as i64))?;
    // the day must exist: 2026/02/30 would run into March
    (number < days_from_civil(y as i64 + (m == 12) as i64, m as i64 % 12 + 1, 1)).then_some(number)
}

/// UTC seconds at which a local day begins, within what `Node::mtime` can hold.
fn day_start(day: i64) -> u64 {
    let local = day * 86400;
    let guess = local - utc_offset(local);
    (local - utc_offset(guess)).clamp(0, u32::MAX as i64 + 1) as u64
}

/// The path of the folder that was asked for last. Nodes are breadth first, so neighbours share it or most of it.
pub struct Trail<T> { stack: Vec<(u32, usize)>, missing: Vec<u32>, pub path: Vec<T> }

impl<T> Trail<T> {
    /// `root`: path of node 0 with its trailing backslash.
    pub fn new(root: Vec<T>) -> Self { Self { stack: vec![(0, root.len())], missing: vec![], path: root } }

    /// Makes `path` that of `folder`, with a trailing backslash; `add` appends one name and its backslash.
    #[inline]
    pub fn enter(&mut self, index: &Index, folder: u32, add: impl Fn(&mut Vec<T>, &[u16])) {
        let mut at = folder;
        loop {
            // node 0 is always at the bottom and never above anything, so the stack cannot run empty
            let (top, len) = self.stack[self.stack.len() - 1];
            if top == at { self.path.truncate(len); break; }
            // parents have lower numbers than their children
            if top > at { self.stack.pop(); } else { self.missing.push(at); at = index.nodes[at as usize].parent; }
        }
        while let Some(f) = self.missing.pop() {
            add(&mut self.path, index.name(f));
            self.stack.push((f, self.path.len()));
        }
    }
}

/// Lower-cased full paths, for terms with a backslash.
pub struct Paths(Trail<u16>);

impl Paths {
    pub fn new(index: &Index) -> Self {
        let mut root: Vec<u16> = index.root.iter().map(|&c| fold(c)).collect();
        if root.last() != Some(&BACKSLASH) { root.push(BACKSLASH); }
        Self(Trail::new(root))
    }

    fn with<R>(&mut self, index: &Index, node: u32, f: impl Fn(&[u16]) -> R) -> R {
        if node == 0 { self.0.enter(index, 0, |_, _| {}); return f(&self.0.path); }
        self.0.enter(index, index.nodes[node as usize].parent, |path, name| { path.extend(name.iter().map(|&c| fold(c))); path.push(BACKSLASH); });
        let len = self.0.path.len();
        self.0.path.extend(index.name(node).iter().map(|&c| fold(c)));
        let r = f(&self.0.path);
        self.0.path.truncate(len);
        r
    }
}

/// Runs `work` over 0..len on all processors, `step` items at a time, and returns the state of every thread.
pub fn parallel<S: Send>(len: usize, step: usize, init: impl Fn() -> S + Sync, work: impl Fn(&mut S, Range<usize>) + Sync) -> Vec<S> {
    let next = AtomicUsize::new(0);
    let run = || {
        let mut state = init();
        loop {
            let a = next.fetch_add(step, Relaxed);
            if a >= len { return state; }
            work(&mut state, a..(a + step).min(len));
        }
    };
    std::thread::scope(|s| {
        // a thread that cannot start leaves its share to the others
        let others: Vec<_> = (1..threads().min(len.div_ceil(step))).filter_map(|_| std::thread::Builder::new().spawn_scoped(s, run).ok()).collect();
        let mut out = vec![run()];
        out.extend(others.into_iter().map(|t| t.join().unwrap_or_else(|e| std::panic::resume_unwind(e))));
        out
    })
}

pub fn threads() -> usize { std::thread::available_parallelism().map_or(4, |n| n.get()) }

/// Names lie in scan order, not tree order: asking for one a few nodes ahead hides most of the wait for memory.
#[inline(always)]
pub fn prefetch_name(index: &Index, node: usize) {
    #[cfg(target_arch = "x86_64")]
    if let Some(n) = index.nodes.get(node) {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        let name = index.names.get(n.name, n.name_len).as_ptr_range();
        unsafe { _mm_prefetch::<_MM_HINT_T0>(name.start as _); _mm_prefetch::<_MM_HINT_T0>(name.end as _); }
    }
}

/// The first four letters as a number that sorts like them: settles most comparisons without touching the names again.
pub fn name_key(name: &[u16]) -> u64 { (0..4).fold(0, |k, i| k << 16 | name.get(i).map_or(0, |&c| fold(c)) as u64) }

/// WizTree's order of names: unit by unit in lower case; the exact spelling only decides between equal ones.
pub fn by_name(index: &Index, a: u32, b: u32) -> Ordering {
    let (a, b) = (index.name(a), index.name(b));
    a.iter().map(|&c| fold(c)).cmp(b.iter().map(|&c| fold(c))).then_with(|| a.cmp(b))
}

/// By the path of the parent folder, a folder before what is inside it; then by name.
fn by_folder(index: &Index, a: u32, b: u32) -> Ordering {
    let up = |i: u32| index.nodes[i as usize].parent;
    let (mut x, mut y, mut cx, mut cy) = (up(a), up(b), NONE, NONE);
    while x != y { if x > y { cx = x; x = up(x); } else { cy = y; y = up(y); } }
    match (cx, cy) { (NONE, NONE) => by_name(index, a, b), (NONE, _) => Ordering::Less, (_, NONE) => Ordering::Greater, _ => by_name(index, cx, cy).then(cx.cmp(&cy)) }
}

/// The first `max` matches in the wanted order, and the totals of ALL matches.
#[derive(Debug, Default)]
pub struct Found { pub nodes: Vec<u32>, pub matches: u64, /** of the matching files; a folder's contents are not added */ pub size: u64, pub alloc: u64 }

/// Searches files (and folders when `folders`) in parallel over the whole index.
pub fn find(index: &Index, filter: &Filter, sort: Sort, descending: bool, max: usize, folders: bool) -> Found {
    let key = |i: u32| { let n = &index.nodes[i as usize]; match sort { Sort::Size => n.size, Sort::Alloc => n.alloc, Sort::Modified => n.mtime as u64, Sort::Name => name_key(index.name(i)), Sort::Folder => 0 } };
    let order = |a: &(u64, u32), b: &(u64, u32)| {
        let o = a.0.cmp(&b.0).then_with(|| match sort { Sort::Name => by_name(index, a.1, b.1), Sort::Folder => by_folder(index, a.1, b.1), _ => Ordering::Equal });
        if descending { o.reverse() } else { o }.then(a.1.cmp(&b.1))
    };
    let room = max.saturating_mul(2).max(4096);
    struct Best { top: Vec<(u64, u32)>, worst: Option<(u64, u32)>, paths: Paths, found: Found }
    let parts = parallel(index.nodes.len(), 1 << 14, || Best { top: vec![], worst: None, paths: Paths::new(index), found: Found::default() }, |b, range| {
        for i in range.start.max(1)..range.end {
            prefetch_name(index, i + 16);
            let (n, i) = (&index.nodes[i], i as u32);
            if n.is_dir() && !folders || !filter.matches_at(index, i, &mut b.paths) { continue; }
            b.found.matches += 1;
            if !n.is_dir() {
                b.found.size = b.found.size.wrapping_add(n.size);
                if !n.is_link() { b.found.alloc = b.found.alloc.wrapping_add(n.alloc); }
            }
            let item = (key(i), i);
            if max == 0 || b.worst.is_some_and(|w| order(&item, &w).is_ge()) { continue; }
            b.top.push(item);
            if b.top.len() >= room {
                b.worst = Some(*b.top.select_nth_unstable_by(max - 1, order).1);
                b.top.truncate(max);
            }
        }
    });
    let (mut out, mut top) = (Found::default(), vec![]);
    for b in parts {
        out.matches += b.found.matches;
        out.size = out.size.wrapping_add(b.found.size);
        out.alloc = out.alloc.wrapping_add(b.found.alloc);
        top.extend(b.top);
    }
    if max > 0 && top.len() > max { top.select_nth_unstable_by(max - 1, order); top.truncate(max); }
    top.sort_unstable_by(order);
    out.nodes = top.into_iter().map(|t| t.1).collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::sample;

    const DAY: u32 = 86400;

    /// Sizes and dates are chosen so that every operator has a match and a miss.
    fn tree() -> Index {
        let mut x = sample(&[
            (10, 5, "Temp", true, 0, 0, false), (11, 10, "Song One.MP3", false, 100, 4096, false), (12, 10, "song.mp3.bak", false, 0, 0, false),
            (13, 5, "Temp2", true, 0, 0, false), (14, 13, "README", false, 5000, 8192, false), (15, 13, "\u{c4}rger.txt", false, 4096, 4096, false),
            (16, 5, "a1.log", false, 3 << 20, 1 << 20, false), (11, 5, "link.mp3", false, 100, 4096, true),
        ]);
        let start = |y, m, d| day_start(days_from_civil(y, m, d)) as u32;
        for (id, t) in [(11, start(2026, 1, 31)), (12, start(2026, 1, 31) - 1), (14, start(2026, 2, 1) - 1), (15, start(2026, 2, 1)), (16, now() as u32)] {
            for n in x.nodes.iter_mut().filter(|n| n.id == id) { n.mtime = t; }
        }
        x
    }

    fn hits(x: &Index, include: &str, exclude: &str, folders: bool) -> Vec<String> {
        let f = Filter::parse(include, exclude).unwrap();
        let found = find(x, &f, Sort::Name, false, 100, folders);
        assert_eq!(found.matches as usize, found.nodes.len());
        for i in 1..x.nodes.len() as u32 { assert_eq!(found.nodes.contains(&i), f.matches(x, i) && (folders || !x.nodes[i as usize].is_dir())); }
        found.nodes.iter().map(|&i| String::from_utf16_lossy(x.name(i))).collect()
    }

    #[test]
    fn every_operator() {
        let x = tree();
        let all = ["a1.log", "link.mp3", "README", "Song One.MP3", "song.mp3.bak", "\u{c4}rger.txt"];
        for (text, want) in [
            ("", &all[..]), ("*", &all), ("  ", &all), ("song", &["Song One.MP3", "song.mp3.bak"]), ("SONG", &["Song One.MP3", "song.mp3.bak"]),
            ("*.mp3", &["link.mp3", "Song One.MP3"]), ("*.", &["README"]), ("a?.log", &["a1.log"]), ("?.log", &[]), ("s*3", &["Song One.MP3"]), ("s*3*", &["Song One.MP3", "song.mp3.bak"]),
            ("song one", &["Song One.MP3"]), ("one song", &["Song One.MP3"]), ("\"one song\"", &[]), ("\"song one\"", &["Song One.MP3"]), ("*.log|*.txt", &["a1.log", "\u{c4}rger.txt"]),
            ("!*.mp3", &["a1.log", "README", "song.mp3.bak", "\u{c4}rger.txt"]), ("song !*.bak", &["Song One.MP3"]), ("\u{e4}RGER", &["\u{c4}rger.txt"]),
            (r"\temp\", &["Song One.MP3", "song.mp3.bak"]), (r"c:\temp*\*e*", &["README", "Song One.MP3", "\u{c4}rger.txt"]), (r"temp\ >0", &["Song One.MP3"]), ("temp", &[]),
            (">4k", &["a1.log", "README"]), (">=4kb", &["a1.log", "README", "\u{c4}rger.txt"]), ("<4096", &["link.mp3", "Song One.MP3", "song.mp3.bak"]), ("<=4K >=0.1k", &["\u{c4}rger.txt"]),
            ("=0", &["song.mp3.bak"]), ("=3m", &["a1.log"]), ("<0", &[]), ("a>=1m", &["a1.log"]), ("a<4k", &["song.mp3.bak"]), (">2.9mb", &["a1.log"]), (">1t", &[]),
            (">2026/01/31 <today", &["\u{c4}rger.txt"]), (">=2026/01/31 <=2026/2/1", &["link.mp3", "README", "Song One.MP3", "\u{c4}rger.txt"]), ("=2026-01-31", &["link.mp3", "README", "Song One.MP3"]),
            ("<=2026/01/31 >1b", &["link.mp3", "README", "Song One.MP3"]), (">today-7", &["a1.log"]), (">=today", &["a1.log"]), (">today", &[]),
        ] { assert_eq!(hits(&x, text, "", false), want, "{text}"); }
        assert_eq!(hits(&x, "song", "*.bak", false), ["Song One.MP3"]);
        assert_eq!(hits(&x, "", "*.mp3|*.bak", false), ["a1.log", "README", "\u{c4}rger.txt"]);
        assert_eq!(hits(&x, "", "song one", false), ["a1.log", "link.mp3", "README", "song.mp3.bak", "\u{c4}rger.txt"]);
        assert_eq!(hits(&x, "temp", "", true), ["Temp", "Temp2"]);
        assert!(Filter::parse(" ", "").unwrap().is_empty() && !Filter::parse("", "a").unwrap().is_empty());
    }

    #[test]
    fn wrong_text_is_explained() {
        for bad in ["\"a", ">", ">abc", ">5x", "a|", "|a", "a | b", "!", "\"\"", ">2026/13/01", ">2026/02/29", ">1.2.3m", "><5", "a>2026/01/01", "=today+1"] {
            let e = Filter::parse(bad, "").expect_err(bad);
            assert!(e.ends_with('.') && e.len() < 120, "{e}");
            assert!(Filter::parse("", bad).is_err());
        }
    }

    #[test]
    fn orders_and_totals() {
        let x = tree();
        let f = Filter::default();
        let names = |sort, down, max| find(&x, &f, sort, down, max, false).nodes.iter().map(|&i| String::from_utf16_lossy(x.name(i))).collect::<Vec<_>>();
        assert_eq!(names(Sort::Size, true, 2), ["a1.log", "README"]);
        assert_eq!(names(Sort::Alloc, true, 1), ["a1.log"]);
        assert_eq!(names(Sort::Name, true, 2), ["\u{c4}rger.txt", "song.mp3.bak"]);
        assert_eq!(names(Sort::Modified, true, 2), ["a1.log", "\u{c4}rger.txt"]);
        assert_eq!(names(Sort::Folder, false, 9), ["a1.log", "link.mp3", "Song One.MP3", "song.mp3.bak", "README", "\u{c4}rger.txt"]);
        // the hard link adds its size, not its space; `max` does not change the totals
        for max in [0, 1, 100] {
            let r = find(&x, &f, Sort::Size, true, max, false);
            assert_eq!((r.nodes.len(), r.matches, r.size, r.alloc), (max.min(6), 6, (3 << 20) + 9296, (1 << 20) + 16384));
        }
        assert!(x.nodes.iter().any(|n| n.mtime > DAY));
    }
}
