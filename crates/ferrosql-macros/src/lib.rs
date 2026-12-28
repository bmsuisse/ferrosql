//! Zero-dependency compile-time SQL template macros for `ferrosql`.
//!
//! Supports Psycopg-style inline variable capture (`sql!("postgres", "SELECT * FROM {t:i} WHERE a = {a}")`),
//! shorthand arguments (`..., t, a`), and explicit overrides (`..., t = expr, a = expr`).

use proc_macro::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};
use std::collections::BTreeMap;

#[proc_macro]
pub fn sql(input: TokenStream) -> TokenStream {
    expand(Mode::Sql, input)
}

#[proc_macro]
pub fn render(input: TokenStream) -> TokenStream {
    expand(Mode::Render, input)
}

#[proc_macro]
pub fn bind(input: TokenStream) -> TokenStream {
    expand(Mode::Bind, input)
}

#[proc_macro]
pub fn fragment(input: TokenStream) -> TokenStream {
    expand(Mode::Fragment, input)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Mode {
    Sql,
    Render,
    Bind,
    Fragment,
}

fn compile_error(message: &str, span: Span) -> TokenStream {
    let mut out = TokenStream::new();
    let mut ident = Ident::new("compile_error", span);
    ident.set_span(span);
    let mut bang = Punct::new('!', Spacing::Alone);
    bang.set_span(span);
    let mut msg = Literal::string(message);
    msg.set_span(span);
    let mut group = Group::new(
        Delimiter::Parenthesis,
        TokenStream::from(TokenTree::Literal(msg)),
    );
    group.set_span(span);
    out.extend([
        TokenTree::Ident(ident),
        TokenTree::Punct(bang),
        TokenTree::Group(group),
    ]);
    out
}

fn split_args(input: TokenStream) -> Vec<Vec<TokenTree>> {
    let mut parts = Vec::new();
    let mut current = Vec::new();
    for tree in input {
        if matches!(&tree, TokenTree::Punct(p) if p.as_char() == ',') {
            parts.push(current);
            current = Vec::new();
        } else {
            current.push(tree);
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

fn parse_string_literal(lit: &Literal) -> Result<String, String> {
    let text = lit.to_string();
    if let Some(rest) = text.strip_prefix('r') {
        let hashes = rest.bytes().take_while(|&b| b == b'#').count();
        let after = &rest[hashes..];
        let suffix = format!("\"{}", "#".repeat(hashes));
        let Some(inner) = after
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix(&suffix))
        else {
            return Err("expected a raw string literal".to_owned());
        };
        return Ok(inner.to_owned());
    }
    let Some(inner) = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Err("expected a string literal template".to_owned());
    };
    unescape(inner)
}

fn unescape(input: &str) -> Result<String, String> {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('\'') => out.push('\''),
            Some('0') => out.push('\0'),
            Some('x') => {
                let hi = chars.next().ok_or("incomplete \\x escape")?;
                let lo = chars.next().ok_or("incomplete \\x escape")?;
                let hex = [hi, lo].into_iter().collect::<String>();
                let byte = u8::from_str_radix(&hex, 16)
                    .map_err(|_| format!("invalid \\x escape: \\x{hex}"))?;
                out.push(byte as char);
            }
            Some('u') => {
                if chars.next() != Some('{') {
                    return Err("expected '{' after \\u".to_owned());
                }
                let mut hex = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some('_') => {}
                        Some(c) => hex.push(c),
                        None => return Err("unterminated \\u{...} escape".to_owned()),
                    }
                }
                let code = u32::from_str_radix(&hex, 16)
                    .map_err(|_| format!("invalid \\u{{{hex}}} escape"))?;
                let decoded =
                    char::from_u32(code).ok_or_else(|| format!("invalid scalar \\u{{{hex}}}"))?;
                out.push(decoded);
            }
            Some('\n') => {
                while matches!(chars.peek(), Some(' ' | '\t' | '\n' | '\r')) {
                    chars.next();
                }
            }
            Some(other) => return Err(format!("unsupported escape sequence: \\{other}")),
            None => return Err("trailing backslash in string literal".to_owned()),
        }
    }
    Ok(out)
}

type Split = (Vec<String>, Vec<(String, String)>);

fn split_named(template: &str) -> Result<Split, String> {
    let mut texts = vec![String::new()];
    let mut slots = Vec::new();
    let mut rest = template;
    while let Some(at) = rest.find(['{', '}']) {
        let (before, brace) = rest.split_at(at);
        let doubled = brace[1..].starts_with(&brace[..1]);
        if let Some(text) = texts.last_mut() {
            text.push_str(before);
            if doubled {
                text.push_str(&brace[..1]);
            }
        }
        if doubled {
            rest = &brace[2..];
            continue;
        }
        let Some((slot, after)) = brace.strip_prefix('{').and_then(|b| b.split_once('}')) else {
            return Err("a single brace in the template: write {{ or }}".to_owned());
        };
        let (name, spec) = slot.split_once(':').unwrap_or((slot, ""));
        if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Err(format!("{{{slot}}} is not a valid slot name"));
        }
        if !matches!(
            spec,
            "" | "i" | "ident" | "l" | "literal" | "table" | "column" | "q"
        ) {
            return Err(format!(
                "unknown format spec {spec:?} on {{{name}}}: use i, l, q, ident, table or column"
            ));
        }
        slots.push((name.to_owned(), spec.to_owned()));
        texts.push(String::new());
        rest = after;
    }
    if let Some(text) = texts.last_mut() {
        text.push_str(rest);
    }
    Ok((texts, slots))
}

fn push_str_lit(buf: &mut String, s: &str) {
    buf.push_str(&Literal::string(s).to_string());
}

fn expand(mode: Mode, input: TokenStream) -> TokenStream {
    let parts = split_args(input);
    let min = if mode == Mode::Fragment { 1 } else { 2 };
    if parts.len() < min {
        let msg = if mode == Mode::Fragment {
            "fragment! expects a template string literal"
        } else {
            "expected (dialect, \"template\", ...)"
        };
        return compile_error(msg, Span::call_site());
    }
    let (dialect_tokens, template_tokens, arg_parts) = if mode == Mode::Fragment {
        (None, &parts[0], &parts[1..])
    } else {
        (Some(&parts[0]), &parts[1], &parts[2..])
    };
    if template_tokens.len() != 1 {
        return compile_error(
            "template must be a single string literal",
            Span::call_site(),
        );
    }
    let (template_str, tmpl_span) = match &template_tokens[0] {
        TokenTree::Literal(lit) => match parse_string_literal(lit) {
            Ok(s) => (s, lit.span()),
            Err(err) => return compile_error(&err, lit.span()),
        },
        other => return compile_error("template must be a string literal", other.span()),
    };
    let (texts, slots) = match split_named(&template_str) {
        Ok(parsed) => parsed,
        Err(err) => return compile_error(&err, tmpl_span),
    };

    let mut explicit: BTreeMap<String, (TokenStream, Span)> = BTreeMap::new();
    for tokens in arg_parts {
        if tokens.is_empty() {
            continue;
        }
        let Some(TokenTree::Ident(ident)) = tokens.first() else {
            return compile_error("expected `name` or `name = expr`", Span::call_site());
        };
        let name = ident.to_string();
        let span = ident.span();
        if explicit.contains_key(&name) {
            return compile_error(&format!("duplicate argument `{name}`"), span);
        }
        let expr_tokens: TokenStream = if tokens.len() == 1 {
            TokenStream::from(TokenTree::Ident(ident.clone()))
        } else if matches!(
            tokens.get(1),
            Some(TokenTree::Punct(p)) if p.as_char() == '=' && p.spacing() == Spacing::Alone
        ) && tokens.len() >= 3
        {
            tokens[2..].iter().cloned().collect()
        } else {
            return compile_error("expected `name` or `name = expr`", span);
        };
        explicit.insert(name, (expr_tokens, span));
    }

    for (name, (_, span)) in &explicit {
        if slots.iter().all(|(slot_name, _)| slot_name != name) {
            return compile_error(&format!("no {{{name}}} in the template"), *span);
        }
    }

    let mut unique_index: BTreeMap<String, usize> = BTreeMap::new();
    let mut bindings: Vec<(usize, TokenStream)> = Vec::new();
    let mut slot_indices: Vec<usize> = Vec::with_capacity(slots.len());
    for (name, _) in &slots {
        let idx = if let Some(&existing) = unique_index.get(name) {
            existing
        } else {
            let idx = bindings.len();
            let expr = match explicit.get(name) {
                Some((tokens, _)) => tokens.clone(),
                None => {
                    if name.starts_with(|c: char| c.is_ascii_digit()) {
                        return compile_error(
                            &format!(
                                "{{{name}}} cannot be captured as a variable; pass `{name} = expr`"
                            ),
                            tmpl_span,
                        );
                    }
                    TokenStream::from(TokenTree::Ident(Ident::new(name, Span::call_site())))
                }
            };
            bindings.push((idx, expr));
            unique_index.insert(name.clone(), idx);
            idx
        };
        slot_indices.push(idx);
    }

    let mut out = TokenStream::new();
    let mut body = TokenStream::new();

    if let Some(d_tokens) = dialect_tokens {
        let mut init = TokenStream::new();
        init.extend(d_tokens.iter().cloned());
        body.extend([
            TokenTree::Ident(Ident::new("let", Span::call_site())),
            TokenTree::Ident(Ident::new("__ferrosql_tmpl_dialect", Span::call_site())),
            TokenTree::Punct(Punct::new('=', Spacing::Alone)),
            TokenTree::Group(Group::new(Delimiter::Parenthesis, init)),
            TokenTree::Punct(Punct::new(';', Spacing::Alone)),
        ]);
    }
    for (idx, expr) in bindings {
        let mut arg_expr = TokenStream::new();
        arg_expr.extend(expr);
        body.extend([
            TokenTree::Ident(Ident::new("let", Span::call_site())),
            TokenTree::Ident(Ident::new(
                &format!("__ferrosql_tmpl_arg_{idx}"),
                Span::call_site(),
            )),
            TokenTree::Punct(Punct::new('=', Spacing::Alone)),
        ]);
        body.extend(
            "::ferrosql::template::Arg::from"
                .parse::<TokenStream>()
                .unwrap_or_default(),
        );
        body.extend([
            TokenTree::Group(Group::new(Delimiter::Parenthesis, arg_expr)),
            TokenTree::Punct(Punct::new(';', Spacing::Alone)),
        ]);
    }

    let tail_src = match mode {
        Mode::Fragment => {
            let mut texts_src = String::from("::std::vec![");
            for t in &texts {
                texts_src.push_str("::std::borrow::Cow::Borrowed(");
                push_str_lit(&mut texts_src, t);
                texts_src.push_str("),");
            }
            texts_src.push(']');

            let mut slots_src = String::from("::std::vec![");
            for (n, s) in &slots {
                slots_src.push_str("(::std::borrow::Cow::Borrowed(");
                push_str_lit(&mut slots_src, n);
                slots_src.push_str("),::std::borrow::Cow::Borrowed(");
                push_str_lit(&mut slots_src, s);
                slots_src.push_str(")),");
            }
            slots_src.push(']');

            let mut args_src = String::from("::std::vec![");
            for idx in slot_indices {
                args_src.push_str(&format!("__ferrosql_tmpl_arg_{idx}.clone(),"));
            }
            args_src.push(']');

            format!("::ferrosql::template::Fragment::new({texts_src},{slots_src},{args_src})")
        }
        Mode::Sql | Mode::Render | Mode::Bind => {
            let mut texts_src = String::from("&[");
            for t in &texts {
                push_str_lit(&mut texts_src, t);
                texts_src.push(',');
            }
            texts_src.push(']');

            let mut slots_src = String::from("&[");
            for (n, s) in &slots {
                slots_src.push('(');
                push_str_lit(&mut slots_src, n);
                slots_src.push(',');
                push_str_lit(&mut slots_src, s);
                slots_src.push_str("),");
            }
            slots_src.push(']');

            let mut args_src = String::from("[");
            for idx in slot_indices {
                args_src.push_str(&format!("__ferrosql_tmpl_arg_{idx}.clone(),"));
            }
            args_src.push(']');

            let finish = match mode {
                Mode::Sql => {
                    "let (mut __ast, __root) = __dialect.parse_one(__tmpl.sql(), ::ferrosql::parser::ParserOptions::default())?;\
                     let __root = __tmpl.fill(&mut __ast, __root, &__args)?;\
                     ::core::result::Result::Ok((__ast, __root))"
                }
                Mode::Render => "__tmpl.render(&__args, ::core::default::Default::default())",
                Mode::Bind => {
                    "__tmpl.bind(&__args, ::core::option::Option::None, ::core::default::Default::default())"
                }
                Mode::Fragment => "",
            };

            format!(
                "(|| -> ::core::result::Result<_, ::ferrosql::template::TemplateError> {{\
                    let __dialect = ::ferrosql::dialects::Dialect::get_or_raise(__ferrosql_tmpl_dialect)?;\
                    let __args = {args_src};\
                    let (__tmpl, __args) = ::ferrosql::template::Template::prepare({texts_src},{slots_src},&__args,&__dialect)?;\
                    {finish}\
                }})()"
            )
        }
    };
    body.extend(tail_src.parse::<TokenStream>().unwrap_or_default());
    out.extend([TokenTree::Group(Group::new(Delimiter::Brace, body))]);
    out
}
