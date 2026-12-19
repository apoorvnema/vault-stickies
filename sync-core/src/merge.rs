//! Three-way merge for sticky notes. Frontmatter is merged key by key (when
//! both sides changed a key, the side with the later `updated:` wins), the body
//! line by line. A body conflict returns `None`: the caller keeps both versions.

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
    let body = diffy::merge(bb, bo, bt).ok()?;
    if !ho && !ht {
        return Some(body);
    }
    let fm = merge_frontmatter(&fb, &fo, &ft);
    let mut out = String::from("---\n");
    for (_, v) in fm {
        out.push_str(&v);
        if !v.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("---\n");
    out.push_str(&body);
    Some(out)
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
}
