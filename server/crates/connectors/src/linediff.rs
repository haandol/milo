//! The unified patch of a file, for a provider that answers only the two versions of it.

use std::fmt::Write;

/// The lines around a change that a hunk shows.
const CONTEXT: usize = 3;

/// The most cells the comparison of two versions may fill.
const MAX_CELLS: usize = 4_000_000;

/// A file's unified patch with how many lines it adds and deletes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub additions: usize,
    pub deletions: usize,
    pub patch: String,
}

/// What a line of the patch says of the two versions.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Kept,
    Deleted,
    Added,
}

/// One line of the patch, with how many lines of each version stand before it.
struct Line<'a> {
    kind: Kind,
    text: &'a str,
    old: usize,
    new: usize,
}

/// The unified patch from `before` to `after` with three lines of context, over the longest common subsequence of the
/// lines between their common start and end. None when that comparison is past the bound on its work; the file is then
/// reported as unknown. A line ends at its `\n` only, and a last line without one is shown as every other.
pub fn unified_patch(before: &str, after: &str) -> Option<Patch> {
    let lines = compare(&split(before), &split(after))?;
    let count = |kind| lines.iter().filter(|line| line.kind == kind).count();
    Some(Patch { additions: count(Kind::Added), deletions: count(Kind::Deleted), patch: hunks(&lines) })
}

fn split(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.strip_suffix('\n').unwrap_or(text).split('\n').collect()
}

/// Every line of either version in the order the patch shows them; a deletion comes before an addition where either
/// could.
fn compare<'a>(old: &[&'a str], new: &[&'a str]) -> Option<Vec<Line<'a>>> {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (middle_old, last) = old[start..].split_at(old.len() - start - end);
    let middle_new = &new[start..new.len() - end];
    let (n, m) = (middle_old.len(), middle_new.len());
    if (n + 1).checked_mul(m + 1).is_none_or(|cells| cells > MAX_CELLS) {
        return None;
    }

    // common[i * width + j]: the length of the longest common subsequence of the middles from i and from j on.
    let width = m + 1;
    let mut common = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            common[i * width + j] = if middle_old[i] == middle_new[j] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }

    let kept = |text: &&'a str, old, new| Line { kind: Kind::Kept, text, old, new };
    let mut lines = Vec::with_capacity(old.len() + m);
    lines.extend(old[..start].iter().enumerate().map(|(at, text)| kept(text, at, at)));
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        let (old, new) = (start + i, start + j);
        if i < n && j < m && middle_old[i] == middle_new[j] {
            lines.push(kept(&middle_old[i], old, new));
            i += 1;
            j += 1;
        } else if i < n && (j == m || common[(i + 1) * width + j] >= common[i * width + j + 1]) {
            lines.push(Line { kind: Kind::Deleted, text: middle_old[i], old, new });
            i += 1;
        } else {
            lines.push(Line { kind: Kind::Added, text: middle_new[j], old, new });
            j += 1;
        }
    }
    lines.extend(last.iter().enumerate().map(|(at, text)| kept(text, start + n + at, start + m + at)));
    Some(lines)
}

/// The changed lines with those around them; changes no more than twice the context apart share a hunk.
fn hunks(lines: &[Line<'_>]) -> String {
    let changed = |from: usize| (from..lines.len()).find(|at| lines[*at].kind != Kind::Kept);
    let mut patch = String::new();
    let mut from = 0;
    while let Some(first) = changed(from) {
        let mut last = first;
        while let Some(next) = changed(last + 1).filter(|next| next - last - 1 <= CONTEXT * 2) {
            last = next;
        }
        let end = lines.len().min(last + CONTEXT + 1);
        if !patch.is_empty() {
            patch.push('\n');
        }
        write_hunk(&mut patch, &lines[first.saturating_sub(CONTEXT)..end]);
        from = end;
    }
    patch
}

fn write_hunk(patch: &mut String, lines: &[Line<'_>]) {
    let (old_start, old_count) = range(lines, Kind::Added, |line| line.old);
    let (new_start, new_count) = range(lines, Kind::Deleted, |line| line.new);
    let _ = write!(patch, "@@ -{old_start},{old_count} +{new_start},{new_count} @@");
    for line in lines {
        let sign = match line.kind {
            Kind::Kept => ' ',
            Kind::Deleted => '-',
            Kind::Added => '+',
        };
        let _ = write!(patch, "\n{sign}{}", line.text);
    }
}

/// The number of a version's first line in the hunk and how many of its lines are in it, all but those of the other
/// version only. Without any, the number is that of the line before.
fn range(lines: &[Line<'_>], other: Kind, before: impl Fn(&Line<'_>) -> usize) -> (usize, usize) {
    let mut own = lines.iter().filter(|line| line.kind != other);
    match own.next() {
        Some(first) => (before(first) + 1, 1 + own.count()),
        None => (before(&lines[0]), 0),
    }
}
