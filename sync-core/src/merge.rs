//! Three-way merge for sticky notes. Frontmatter is merged key by key (when
//! both sides changed a key, the side with the later `updated:` wins), the body
//! item by item for checklists, otherwise line by line. A body conflict returns
//! `None`: the caller keeps both versions.

use crate::checklist;

/// Splits `---\n...\n---\n` frontmatter from the body. No frontmatter gives
/// an empty list.
fn split(text: &str) -> (Vec<(String, String)>, &str, bool) {
    let Some(rest) = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n")) else {
        return (Vec::new(), text, false);
    };
    let mut offset = text.len() - rest.len();
    let mut blocks: Vec<(String, String)> = Vec::new();
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let bare = line.trim_end_matches(['\r', '\n']);
        if bare == "---" {
            return (blocks, &text[offset..], true);
        }
        let starts_key = !line.starts_with([' ', '\t', '-', '#']) && bare.contains(':');
        match (starts_key, blocks.last_mut()) {
            (false, Some(last)) => last.1.push_str(line),
            _ => {
                let key = if starts_key { bare.split(':').next().unwrap().trim().to_string() } else { String::new() };
                blocks.push((key, line.to_string()));
            }
        }
    }
    // An unterminated block is not frontmatter.
    (Vec::new(), text, false)
}

fn get<'a>(blocks: &'a [(String, String)], key: &str) -> Option<&'a str> {
    blocks.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn updated(blocks: &[(String, String)]) -> String {
    get(blocks, "updated").map(|l| l.split_once(':').map(|x| x.1).unwrap_or("").trim().to_string()).unwrap_or_default()
}

fn merge_frontmatter(
    base: &[(String, String)],
    ours: &[(String, String)],
    theirs: &[(String, String)],
) -> Vec<(String, String)> {
    let theirs_wins = updated(theirs) >= updated(ours);
    let mut keys: Vec<&str> = Vec::new();
    for (k, _) in ours.iter().chain(theirs.iter()) {
        if !keys.contains(&k.as_str()) {
            keys.push(k);
        }
    }
    let mut out = Vec::new();
    for k in keys {
        let (b, o, t) = (get(base, k), get(ours, k), get(theirs, k));
        let pick = if o == t {
            o
        } else if o == b {
            t
        } else if t == b {
            o
        } else if theirs_wins {
            t
        } else {
            o
        };
        if let Some(v) = pick {
            out.push((k.to_string(), v.to_string()));
        }
    }
    out
}

/// Merges two edits of a note's text without its frontmatter. `None` means the
/// edits overlap and both versions should be kept.
pub fn merge_body(base: &str, ours: &str, theirs: &str) -> Option<String> {
    if ours == theirs || theirs == base {
        return Some(ours.to_string());
    }
    if ours == base {
        return Some(theirs.to_string());
    }
    checklist::merge(base, ours, theirs).or_else(|| diffy::merge(base, ours, theirs).ok())
}

/// Merges two edits of `base`. `None` means the body edits overlap.
pub fn merge_note(base: &str, ours: &str, theirs: &str) -> Option<String> {
    if ours == theirs {
        return Some(ours.to_string());
    }
    if ours == base {
        return Some(theirs.to_string());
    }
    if theirs == base {
        return Some(ours.to_string());
    }
    let (fb, bb, _) = split(base);
    let (fo, bo, ho) = split(ours);
    let (ft, bt, ht) = split(theirs);
    let body = merge_body(bb, bo, bt)?;
    if !ho && !ht {
        return Some(body);
    }
    Some(join(merge_frontmatter(&fb, &fo, &ft), &body))
}

/// For two versions without a common base (a first sync, say): when they say
/// the same and differ only in frontmatter, that is merged and nobody needs a
/// second copy. `None` when the text differs.
pub fn merge_without_base(ours: &str, theirs: &str) -> Option<String> {
    let (fo, bo, _) = split(ours);
    let (ft, bt, _) = split(theirs);
    if bo.trim_start_matches('\n').trim_end() != bt.trim_start_matches('\n').trim_end() {
        return None;
    }
    let fm = merge_frontmatter(&[], &fo, &ft);
    Some(if fm.is_empty() { bt.to_string() } else { join(fm, bt) })
}

fn join(fm: Vec<(String, String)>, body: &str) -> String {
    let mut out = String::from("---\n");
    for (_, v) in fm {
        out.push_str(&v);
        if !v.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("---\n");
    out.push_str(body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(color: &str, updated: &str, body: &str) -> String {
        format!("---\ncolor: {color}\ncssclasses: [sticky, sticky-{color}]\ncreated: 2026-12-17 18:02\nupdated: {updated}\ntags: [sticky]\n---\n{body}")
    }

    #[test]
    fn edits_on_different_lines_merge() {
        let base = note("yellow", "2026-12-17 18:05", "# Shop\n- [ ] milk\n- [ ] eggs\n- [ ] bread\n");
        let ours = note("yellow", "2026-12-18 09:00", "# Shop\n- [x] milk\n- [ ] eggs\n- [ ] bread\n");
        let theirs = note("yellow", "2026-12-18 09:01", "# Shop\n- [ ] milk\n- [ ] eggs\n- [ ] bread\n- [ ] tea\n");
        let m = merge_note(&base, &ours, &theirs).unwrap();
        assert_eq!(m, note("yellow", "2026-12-18 09:01", "# Shop\n- [x] milk\n- [ ] eggs\n- [ ] bread\n- [ ] tea\n"));
    }

    #[test]
    fn frontmatter_merges_by_key() {
        let base = note("yellow", "1", "a\n");
        // ours recolors, theirs pins and edits the body
        let ours = note("blue", "2", "a\n").replace("sticky-yellow", "sticky-blue");
        let theirs = note("yellow", "3", "a\nb\n").replace("tags:", "pinned: true\ntags:");
        let m = merge_note(&base, &ours, &theirs).unwrap();
        assert!(m.contains("color: blue\n"));
        assert!(m.contains("sticky-blue"));
        assert!(m.contains("pinned: true\n"));
        assert!(m.contains("updated: 3\n"));
        assert!(m.ends_with("---\na\nb\n"));
    }

    #[test]
    fn same_line_edits_conflict() {
        let base = note("yellow", "1", "hello\n");
        let ours = note("yellow", "2", "hello there\n");
        let theirs = note("yellow", "3", "hello world\n");
        assert_eq!(merge_note(&base, &ours, &theirs), None);
    }

    #[test]
    fn keeps_unknown_keys_and_multiline_values() {
        let base = "---\naliases:\n  - a\ncolor: yellow\n---\nx\n";
        let ours = "---\naliases:\n  - a\n  - b\ncolor: yellow\n---\nx\n";
        let theirs = "---\naliases:\n  - a\ncolor: pink\n---\nx\ny\n";
        let m = merge_note(base, ours, theirs).unwrap();
        assert_eq!(m, "---\naliases:\n  - a\n  - b\ncolor: pink\n---\nx\ny\n");
    }

    #[test]
    fn notes_without_frontmatter() {
        assert_eq!(merge_note("a\nb\nc\n", "A\nb\nc\n", "a\nb\nC\n").as_deref(), Some("A\nb\nC\n"));
    }

    const LIST: &str = "- [ ] one\n- [ ] two\n- [ ] three\n- [ ] four\n- [ ] five\n";

    #[test]
    fn ticks_on_neighbouring_items_merge() {
        let ours = LIST.replace("[ ] one", "[x] one");
        let theirs = LIST.replace("[ ] two", "[x] two");
        let want = "- [x] one\n- [x] two\n- [ ] three\n- [ ] four\n- [ ] five\n";
        assert_eq!(merge_note(LIST, &ours, &theirs).as_deref(), Some(want));
    }

    #[test]
    fn ticks_that_move_items_to_the_end_merge() {
        let ours = "- [ ] two\n- [ ] three\n- [ ] four\n- [ ] five\n- [x] one\n";
        let theirs = "- [ ] one\n- [ ] two\n- [ ] three\n- [ ] five\n- [x] four\n";
        let want = "- [ ] two\n- [ ] three\n- [ ] five\n- [x] four\n- [x] one\n";
        assert_eq!(merge_note(LIST, ours, theirs).as_deref(), Some(want));
    }

    #[test]
    fn different_items_added_at_the_end_are_both_kept() {
        let m = merge_note(LIST, &format!("{LIST}- [ ] tea\n"), &format!("{LIST}- [ ] jam\n")).unwrap();
        assert_eq!(m, format!("{LIST}- [ ] jam\n- [ ] tea\n"));
    }

    #[test]
    fn an_item_moved_on_both_sides_is_not_doubled() {
        let ours = "- [ ] two\n- [ ] three\n- [ ] one\n- [ ] four\n- [ ] five\n";
        let theirs = "- [ ] two\n- [ ] three\n- [ ] four\n- [ ] five\n- [x] one\n";
        let m = merge_note(LIST, ours, theirs).unwrap();
        assert_eq!(m, "- [ ] two\n- [ ] three\n- [x] one\n- [ ] four\n- [ ] five\n");
    }

    #[test]
    fn a_reworded_item_merges_with_a_tick_elsewhere() {
        let ours = LIST.replace("two", "two pints");
        let theirs = "- [ ] two\n- [ ] three\n- [ ] four\n- [ ] five\n- [x] one\n";
        for m in [merge_note(LIST, &ours, theirs).unwrap(), merge_note(LIST, theirs, &ours).unwrap()] {
            assert_eq!(m, "- [ ] two pints\n- [ ] three\n- [ ] four\n- [ ] five\n- [x] one\n");
        }
    }

    #[test]
    fn an_edit_is_never_dropped_for_a_tick_or_a_delete() {
        // The same item reworded two ways, reworded and ticked, deleted and ticked.
        let reworded = LIST.replace("two", "two pints");
        assert_eq!(merge_note(LIST, &reworded, &LIST.replace("two", "two loaves")), None);
        assert_eq!(merge_note(LIST, &reworded, &LIST.replace("[ ] two", "[x] two")), None);
        assert_eq!(merge_note(LIST, &LIST.replace("- [ ] two\n", ""), &LIST.replace("[ ] two", "[x] two")), None);
    }

    #[test]
    fn a_new_sub_item_never_ends_up_under_another_item() {
        let base = "- [ ] shop\n  - [ ] milk\n- [ ] work\n- [ ] home\n";
        let ours = "- [ ] shop\n  - [ ] milk\n  - [ ] eggs\n- [ ] work\n- [ ] home\n";
        let theirs = "- [ ] work\n- [ ] home\n- [x] shop\n  - [ ] milk\n";
        for m in [merge_note(base, ours, theirs), merge_note(base, theirs, ours)].into_iter().flatten() {
            assert_eq!(m, "- [ ] work\n- [ ] home\n- [x] shop\n  - [ ] milk\n  - [ ] eggs\n");
        }
    }

    #[test]
    fn text_around_a_list_survives_a_list_merge() {
        let base = "# Shop\n- [ ] milk\n- [ ] eggs\n\nCall mum\n";
        let ours = "# Shop\n- [ ] eggs\n- [x] milk\n\nCall mum\n";
        let theirs = "# Shop\n- [ ] milk\n- [x] eggs\n\nCall mum\n";
        assert_eq!(merge_note(base, ours, theirs).unwrap(), "# Shop\n- [x] eggs\n- [x] milk\n\nCall mum\n");
    }

    /// Random edits of a list on two sides: whatever merges keeps every tick,
    /// addition and deletion, once each.
    #[test]
    fn random_checklist_edits_lose_nothing() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut below = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        type List = Vec<(String, bool)>;
        let text = |l: &List| l.iter().map(|(t, d)| format!("- [{}] {t}\n", if *d { 'x' } else { ' ' })).collect::<String>();
        let mut merged = 0;
        for round in 0..20_000 {
            let base: List = (0..1 + below(6)).map(|i| (format!("item {i}"), below(3) == 0)).collect();
            let mut side = |name: &str| {
                let mut l = base.clone();
                for e in 0..1 + below(3) {
                    let at = below(l.len() + 1);
                    match below(4) {
                        0 => l.insert(at, (format!("{name} {e}"), false)),
                        1 if at < l.len() => drop(l.remove(at)),
                        // Tick or untick, and move to the end like the apps do.
                        _ if at < l.len() => {
                            let (t, d) = l.remove(at);
                            l.push((t, !d));
                        }
                        _ => {}
                    }
                }
                l
            };
            let (ours, theirs) = (side("ours"), side("theirs"));
            let (b, o, t) = (text(&base), text(&ours), text(&theirs));
            let Some(m) = merge_note(&b, &o, &t) else { continue };
            merged += 1;
            let ctx = format!("round {round}\n{b}--\n{o}--\n{t}--\n{m}");
            let find = |l: &List, k: &str| l.iter().find(|(t, _)| t == k).map(|(_, d)| *d);
            let mut names: Vec<&String> = base.iter().chain(&ours).chain(&theirs).map(|(t, _)| t).collect();
            names.sort();
            names.dedup();
            for k in names {
                let (was, x, y) = (find(&base, k), find(&ours, k), find(&theirs, k));
                let mut want = if x == was { y } else { x };
                // Deleted on one side and ticked on the other: the tick wins.
                if was.is_some() && x != y && x != was && y != was {
                    want = x.or(y);
                }
                let got: Vec<&str> = m.lines().filter(|l| l[6..] == **k).collect();
                assert_eq!(got.len(), want.is_some() as usize, "{k}: {ctx}");
                if let Some(d) = want {
                    assert_eq!(got[0].starts_with("- [x]"), d, "{k}: {ctx}");
                }
            }
        }
        assert!(merged > 15_000, "only {merged} of 20000 merged");
    }
}
