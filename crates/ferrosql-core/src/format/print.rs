//! Printer pass over the flat [`Op`] stream produced by [`super::layout`].

use super::directives::fmt_directive;
use super::layout::Op;
use super::{Options, Style};

/// The deepest indentation, so that nesting cannot make the output quadratic.
const MAX_INDENT: usize = 120;

fn width(text: &str) -> usize {
    text.chars().count()
}

fn trailing_comment(
    ops: &[Op<'_>],
    needs: &[usize],
    at: usize,
    mut active: &[bool],
    col: usize,
    max_width: usize,
) -> bool {
    for (j, op) in ops.iter().enumerate().skip(at + 1) {
        match *op {
            Op::Nothing | Op::Indent | Op::Dedent | Op::Space => {}
            Op::Close => {
                active = active.split_last().map_or(&[], |(_, rest)| rest);
            }
            Op::Open => {
                let inside = active.last() != Some(&false);
                return inside
                    && col.saturating_add(needs[j]) > max_width
                    && matches!(
                        ops.get(j + 1..j + 3),
                        Some([Op::Indent, Op::Line | Op::Break])
                    );
            }
            Op::Newline | Op::Raw(_) => return true,
            Op::Line | Op::Break => return active.last() == Some(&true),
            Op::Comment(next) => return next.own,
            Op::Text(_) => return false,
        }
    }
    false
}

pub(super) fn print(ops: &[Op<'_>], options: &Options, newline: &str) -> String {
    // What has to fit behind each `Open`: the group, and what follows up to the next break point
    let mut needs = vec![0_usize; ops.len()];
    let mut rest = 0_usize;
    for (at, op) in ops.iter().enumerate().rev() {
        match op {
            Op::Text(text) => rest += width(text),
            Op::Space => rest += 1,
            // Not even one that ends no line: it would once the line is broken after it
            Op::Comment(_) | Op::Raw(_) | Op::Line | Op::Break | Op::Newline => rest = 0,
            Op::Close => needs[at] = rest,
            Op::Nothing | Op::Open | Op::Indent | Op::Dedent => {}
        }
    }
    let mut open = Vec::new();
    let (mut flat, mut forced) = (0_usize, 0_usize);
    for (at, op) in ops.iter().enumerate() {
        match op {
            Op::Text(text) => flat += width(text),
            Op::Space | Op::Line => flat += 1,
            Op::Comment(comment) if !comment.own && !comment.ends => {
                flat += width(comment.text) + 1
            }
            Op::Comment(_) | Op::Raw(_) | Op::Newline => forced += 1,
            Op::Open => open.push((at, flat, forced)),
            Op::Close => {
                if let Some((start, before, breaks)) = open.pop() {
                    needs[start] = match forced == breaks {
                        true => flat - before + needs[at],
                        false => usize::MAX,
                    };
                }
            }
            Op::Nothing | Op::Break | Op::Indent | Op::Dedent => {}
        }
    }

    let mut out = Printer {
        text: String::new(),
        newline,
        step: usize::from(options.indent),
        indent: 0,
        column: 0,
        spaces: 0,
        must_break: false,
    };
    let mut broken = Vec::new();
    for (at, op) in ops.iter().enumerate() {
        match *op {
            Op::Nothing => {}
            Op::Text(text) => out.write(text),
            Op::Line | Op::Break if broken.last() == Some(&true) => out.break_line(),
            Op::Space | Op::Line => out.spaces = 1,
            Op::Break => {}
            Op::Newline => out.break_line(),
            Op::Open => {
                let start = out.start();
                let inside = broken.last() != Some(&false);
                // Keep `ON`'s body broken when a comment already forced a newline before it
                let after_break = out.must_break
                    && matches!(ops.get(at + 1..at + 3), Some([Op::Indent, Op::Line]));
                broken
                    .push(after_break || inside && start.saturating_add(needs[at]) > options.width);
            }
            Op::Close => drop(broken.pop()),
            Op::Indent => out.indent += 1,
            Op::Dedent => out.indent = out.indent.saturating_sub(1),
            Op::Raw(raw) => {
                out.break_line();
                out.text.push_str(raw);
                out.column = match raw.rfind('\n') {
                    Some(line) => width(&raw[line + 1..]),
                    None => width(raw),
                };
                out.must_break = true;
            }
            Op::Comment(comment) => {
                if comment.own {
                    out.break_line();
                    if comment.blank {
                        out.text.push_str(newline);
                    }
                    if fmt_directive(comment.text).is_some() {
                        out.text.push_str(comment.indent);
                        out.text.push_str(comment.text);
                        out.column = width(comment.indent) + width(comment.text);
                        out.must_break = comment.ends;
                        continue;
                    }
                }
                let two_spaces = options.style == Style::Sqlfmt
                    && !comment.own
                    && (comment.ends
                        || trailing_comment(
                            ops,
                            &needs,
                            at,
                            &broken,
                            out.start().saturating_add(width(comment.text) + 2),
                            options.width,
                        ));
                out.spaces = if two_spaces { 2 } else { 1 };
                out.write(comment.text);
                out.must_break = comment.ends;
            }
        }
    }
    out.text
}

struct Printer<'a> {
    text: String,
    newline: &'a str,
    /// Columns per indentation.
    step: usize,
    indent: usize,
    /// 0 is the start of a line, whose indentation is not written yet.
    column: usize,
    /// Spaces due before the next text (0, 1, or 2).
    spaces: usize,
    must_break: bool,
}

impl Printer<'_> {
    fn break_line(&mut self) {
        if self.column > 0 {
            self.text.push_str(self.newline);
        }
        (self.column, self.spaces, self.must_break) = (0, 0, false);
    }

    /// The column at which the next text starts.
    fn start(&self) -> usize {
        if self.column == 0 || self.must_break {
            (self.indent * self.step).min(MAX_INDENT)
        } else {
            self.column + self.spaces
        }
    }

    fn write(&mut self, text: &str) {
        if self.must_break {
            self.break_line();
        }
        let start = self.start();
        self.text
            .extend(std::iter::repeat_n(' ', start - self.column));
        self.text.push_str(text);
        self.column = match text.rfind('\n') {
            Some(line) => width(&text[line + 1..]),
            None => start + width(text),
        };
        self.spaces = 0;
    }
}
