//! Three-way merge for notes with checklists, item by item instead of line by
//! line. The apps move ticked items to the end of their list, so two ticks
//! anywhere in a list touch the same lines and a line merge calls that a
//! conflict. Here an item is known by its text, so ticks, moves, additions and
//! deletions of different items combine.
//!
//! It is careful rather than clever: `None` means "can't be sure", and the
//! caller falls back to the line merge (and, failing that, keeps both versions).

use std::collections::{HashMap, HashSet};

/// Longer notes go to the line merge.
const MAX_LINES: usize = 5000;

#[derive(Clone, Debug, PartialEq)]
struct Task {
    indent: String,
    marker: char,
    checked: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Line {
    /// What the line is known by: an item's text, or for any other line the
    /// whole line and how many times it occurred before.
    key: String,
    /// The line as written (for items, the text after the box).
    text: String,
    task: Option<Task>,
}

fn parse_task(line: &str) -> Option<(Task, &str)> {
    let rest = line.trim_start_matches([' ', '\t']);
    let indent = &line[..line.len() - rest.len()];
    let marker = rest.chars().next().filter(|c| "-*+".contains(*c))?;
    let rest = rest[1..].strip_prefix(" [")?;
    let checked = match rest.chars().next()? {
        ' ' => false,
        'x' | 'X' => true,
        _ => return None,
    };
    let text = rest[1..].strip_prefix("] ")?;
    Some((Task { indent: indent.to_string(), marker, checked }, text))
}

impl Line {
    /// Nesting depth: headings are above everything, blank lines have none.
    fn depth(&self) -> Option<i64> {
        match &self.task {
            Some(t) => Some(t.indent.len() as i64),
            None if self.text.trim().is_empty() => None,
            None if self.text.starts_with('#') => Some(-1),
            None => Some((self.text.len() - self.text.trim_start().len()) as i64),
        }
    }

    fn write(&self) -> String {
        match &self.task {
            Some(t) => format!("{}{} [{}] {}", t.indent, t.marker, if t.checked { 'x' } else { ' ' }, self.text),
            None => self.text.clone(),
        }
    }
}

/// One version of the note.
struct Version {
    lines: Vec<Line>,
    at: HashMap<String, usize>,
}

impl Version {
    fn parse(body: &str) -> Option<Version> {
        let mut lines = Vec::new();
        let mut at = HashMap::new();
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for l in body.lines() {
            let line = match parse_task(l) {
                Some((task, text)) => Line { key: format!("item {text}"), text: text.to_string(), task: Some(task) },
                None => {
                    let n = seen.entry(l).or_default();
                    *n += 1;
                    Line { key: format!("line {n} {l}"), text: l.to_string(), task: None }
                }
            };
            // Two items with the same text can't be told apart.
            if at.insert(line.key.clone(), lines.len()).is_some() {
                return None;
            }
            lines.push(line);
        }
        (lines.len() <= MAX_LINES).then_some(Version { lines, at })
    }

    fn get(&self, key: &str) -> Option<&Line> {
        self.at.get(key).map(|i| &self.lines[*i])
    }

    /// The line each line is nested under: an item for sub-items, a heading for the rest.
    fn parents(&self) -> HashMap<&str, Option<&str>> {
        let mut open: Vec<(i64, &str)> = Vec::new();
        let mut out = HashMap::new();
        for l in &self.lines {
            let Some(d) = l.depth() else { continue };
            open.retain(|(o, _)| *o < d);
            out.insert(l.key.as_str(), open.last().map(|(_, k)| *k));
            open.push((d, &l.key));
        }
        out
    }

    fn other_lines(&self) -> Vec<&str> {
        self.lines.iter().filter(|l| l.task.is_none()).map(|l| l.text.as_str()).collect()
    }

    /// Lines of `base` that are in another order here: the fewest that explain it.
    fn moved(&self, base: &Version) -> HashSet<&str> {
        let common: Vec<(&str, usize)> =
            self.lines.iter().filter_map(|l| base.at.get(&l.key).map(|i| (l.key.as_str(), *i))).collect();
        // The longest run of lines still in the base's order stayed put.
        let mut tails: Vec<usize> = Vec::new();
        let mut before: Vec<Option<usize>> = Vec::new();
        for (i, (_, pos)) in common.iter().enumerate() {
            let k = tails.partition_point(|t| common[*t].1 < *pos);
            before.push(k.checked_sub(1).map(|p| tails[p]));
            if k == tails.len() {
                tails.push(i);
            } else {
                tails[k] = i;
            }
        }
        let mut moved: HashSet<&str> = common.iter().map(|(k, _)| *k).collect();
        let mut stayed = tails.last().copied();
        while let Some(i) = stayed {
            moved.remove(common[i].0);
            stayed = before[i];
        }
        moved
    }
}

/// The side that changed a value wins; `None` when both changed it differently.
fn pick<T: PartialEq + Clone>(base: Option<&T>, ours: &T, theirs: &T) -> Option<T> {
    if ours == theirs || base == Some(theirs) {
        Some(ours.clone())
    } else if base == Some(ours) {
        Some(theirs.clone())
    } else {
        None
    }
}

fn merge_task(base: Option<&Task>, ours: &Task, theirs: &Task) -> Option<Task> {
    Some(Task {
        indent: pick(base.map(|t| &t.indent), &ours.indent, &theirs.indent)?,
        marker: pick(base.map(|t| &t.marker), &ours.marker, &theirs.marker)?,
        checked: pick(base.map(|t| &t.checked), &ours.checked, &theirs.checked)?,
    })
}

/// Merges two edits of a body with checklists. `None`: not a checklist, or not
/// certain what the result should be.
pub(crate) fn merge(base: &str, ours: &str, theirs: &str) -> Option<String> {
    // The apps leave an empty line under the frontmatter, Obsidian needn't.
    let lead = |s: &str| s.len() - s.trim_start_matches('\n').len();
    let blank = pick(Some(&lead(base)), &lead(ours), &lead(theirs)).unwrap_or(1);
    let end = if ours.ends_with('\n') || theirs.ends_with('\n') { "\n" } else { "" };

    let b = Version::parse(base.trim_start_matches('\n'))?;
    let o = Version::parse(ours.trim_start_matches('\n'))?;
    let t = Version::parse(theirs.trim_start_matches('\n'))?;
    if [&b, &o, &t].iter().all(|v| v.lines.iter().all(|l| l.task.is_none())) {
        return None;
    }
    let (moved_o, moved_t) = (o.moved(&b), t.moved(&b));

    // Other text belongs where it was written: it may change on one side, as
    // long as the other side didn't move things around it.
    let (text_o, text_t) = (o.other_lines() != b.other_lines(), t.other_lines() != b.other_lines());
    if (text_o && text_t) || (text_o && !moved_t.is_empty()) || (text_t && !moved_o.is_empty()) {
        return None;
    }

    // An item gone from both sides while both wrote new ones may be one item
    // reworded in two ways.
    let added = |v: &Version, other: &Version| {
        v.lines.iter().any(|l| l.task.is_some() && !b.at.contains_key(&l.key) && !other.at.contains_key(&l.key))
    };
    let gone = b.lines.iter().any(|l| l.task.is_some() && !o.at.contains_key(&l.key) && !t.at.contains_key(&l.key));
    if gone && added(&o, &t) && added(&t, &o) {
        return None;
    }

    // Start from our lines, without what they deleted or moved.
    let mut out: Vec<Line> = Vec::new();
    for l in &o.lines {
        let (in_b, in_t) = (b.get(&l.key), t.get(&l.key));
        match (in_b, in_t) {
            (Some(was), None) if was == l => {}
            (Some(_), None) => return None, // deleted there, changed here
            _ if moved_t.contains(l.key.as_str()) && !moved_o.contains(l.key.as_str()) => {}
            _ => out.push(l.clone()),
        }
    }
    // Then put in what they added or moved, after the line it follows there.
    let parents_t = t.parents();
    for (i, l) in t.lines.iter().enumerate() {
        match (b.get(&l.key), o.get(&l.key)) {
            (Some(was), None) if was == l => continue,
            (Some(_), None) => return None, // deleted here, changed there
            _ => {}
        }
        if out.iter().any(|x| x.key == l.key) {
            continue;
        }
        let parent = parents_t.get(l.key.as_str()).copied().flatten();
        let nested = l.depth().unwrap_or(0) > 0;
        let after = t.lines[..i].iter().rev().find_map(|p| {
            let key = p.key.as_str();
            // A line we moved is no guide to the place, except inside its own sub-list.
            let family = nested && (parent == Some(key) || parents_t.get(key).copied().flatten() == parent);
            if moved_o.contains(key) && !family {
                return None;
            }
            out.iter().position(|x| x.key == p.key)
        });
        let mut at = after.map_or(0, |p| p + 1);
        // Not between an item and its sub-items.
        if let Some(d) = after.and_then(|p| out[p].depth()).filter(|d| *d >= 0 && l.depth().unwrap_or(0) <= *d) {
            while out.get(at).and_then(Line::depth).is_some_and(|x| x > d) {
                at += 1;
            }
        }
        out.insert(at, l.clone());
    }
    for l in &mut out {
        if let (Some(x), Some(y)) = (o.get(&l.key), t.get(&l.key)) {
            if let (Some(ours), Some(theirs)) = (&x.task, &y.task) {
                l.task = Some(merge_task(b.get(&l.key).and_then(|z| z.task.as_ref()), ours, theirs)?);
            }
        }
    }

    // Every line must still be under the item or heading it was put under.
    let text = out.iter().map(Line::write).collect::<Vec<_>>().join("\n");
    let merged = Version::parse(&text)?;
    let (pb, po) = (b.parents(), o.parents());
    for (key, parent) in merged.parents() {
        let want = match (pb.get(key), po.get(key), parents_t.get(key)) {
            (was, Some(x), Some(y)) => pick(was, x, y)?,
            (_, Some(x), None) | (_, None, Some(x)) => *x,
            (_, None, None) => return None,
        };
        if want != parent {
            return None;
        }
    }
    let end = if out.is_empty() { "" } else { end };
    Some(format!("{}{text}{end}", "\n".repeat(blank)))
}
