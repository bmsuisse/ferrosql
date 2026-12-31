//! `-- fmt: off` / `-- fmt: on` directive detection and script-level gap slicing.

use crate::tokenizer_core::py_isspace;
use crate::tokens::TokenizerConfig;

/// `Some(true)` for `-- fmt: off`, `Some(false)` for `-- fmt: on`, `None` otherwise.
pub(super) fn fmt_directive(comment: &str) -> Option<bool> {
    let rest = comment.strip_prefix("--")?.trim_ascii_start();
    if !rest
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("fmt:"))
    {
        return None;
    }
    match rest[4..].split_ascii_whitespace().next()? {
        word if word.eq_ignore_ascii_case("off") => Some(true),
        word if word.eq_ignore_ascii_case("on") => Some(false),
        _ => None,
    }
}

/// A comment found inside whitespace between two tokens, with byte offsets into the gap.
pub(super) struct RawComment<'a> {
    pub text: &'a str,
    pub indent: &'a str,
    pub own: bool,
    pub ends: bool,
    pub blank: bool,
    pub end: usize,
    /// Byte right after this comment and its line break, if one follows immediately.
    pub after_line: usize,
}

/// Scans `gap` into comments using `config`'s comment rules; `None` on non-comment/unclosed text.
pub(super) fn scan_comments<'a>(
    gap: &'a str,
    config: &TokenizerConfig,
) -> Option<(Vec<RawComment<'a>>, usize)> {
    let mut comments: Vec<RawComment<'a>> = Vec::new();
    let (mut at, mut lines) = (0, 0);
    while let Some(next) = gap[at..].chars().next() {
        if py_isspace(next) {
            at += next.len_utf8();
            lines += usize::from(next == '\n');
            continue;
        }
        let rest = &gap[at..];
        let (open, close) = config
            .comments
            .iter()
            .filter(|(open, _)| rest.starts_with(open.as_str()))
            .max_by_key(|(open, _)| open.len())?;
        let length = match close {
            Some(close) => block_comment_len(rest, open, close, config.nested_comments)?,
            None if config.comments_terminate_at_newline_only => {
                rest.find('\n').unwrap_or(rest.len())
            }
            None => rest.find(['\n', '\r']).unwrap_or(rest.len()),
        };
        if let Some(last) = comments.last_mut() {
            last.ends |= lines > 0;
        }
        let end = at + length;
        let after_line = match gap[end..].strip_prefix("\r\n") {
            Some(_) => end + 2,
            None if gap[end..].starts_with(['\n', '\r']) => end + 1,
            None => end,
        };
        let line_start = gap[..at].rfind(['\n', '\r']).map_or(0, |i| i + 1);
        comments.push(RawComment {
            text: gap[at..end].trim_end_matches('\r'),
            indent: &gap[line_start..at],
            own: lines > 0,
            ends: close.is_none(),
            blank: lines > 1,
            end,
            after_line,
        });
        at = end;
        lines = 0;
    }
    if let Some(last) = comments.last_mut() {
        last.ends |= lines > 0;
    }
    Some((comments, lines))
}

fn block_comment_len(text: &str, open: &str, close: &str, nested: bool) -> Option<usize> {
    let (mut at, mut depth) = (open.len(), 1);
    loop {
        let rest = &text[at..];
        if rest.starts_with(close) {
            at += close.len();
            depth -= 1;
            if depth == 0 {
                return Some(at);
            }
        } else if nested && rest.starts_with(open) {
            at += open.len();
            depth += 1;
        } else {
            at += rest.chars().next()?.len_utf8();
        }
    }
}

/// Walks `gap` between statements, updating `fmt_off` when `-- fmt: off` / `-- fmt: on` appear.
/// Calls `write_fmt` for slices outside `fmt: off` and pushes slices inside `fmt: off` verbatim.
pub(super) fn write_gap(
    gap: &str,
    config: &TokenizerConfig,
    fmt_off: &mut bool,
    out: &mut String,
    mut write_fmt: impl FnMut(&str, &mut String),
) {
    let Some((comments, _)) = scan_comments(gap, config) else {
        out.push_str(gap);
        return;
    };
    let mut cursor = 0;
    for comment in comments {
        let Some(toggle) = fmt_directive(comment.text) else {
            continue;
        };
        if !*fmt_off && toggle {
            write_fmt(&gap[cursor..comment.after_line], out);
            cursor = comment.after_line;
            *fmt_off = true;
        } else if *fmt_off && !toggle {
            out.push_str(&gap[cursor..comment.end]);
            cursor = comment.end;
            *fmt_off = false;
        }
    }
    if *fmt_off {
        out.push_str(&gap[cursor..]);
    } else if cursor < gap.len() {
        write_fmt(&gap[cursor..], out);
    }
}
