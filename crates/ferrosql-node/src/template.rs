//! Node-API SQL templating bindings split out of `lib.rs`.

use std::borrow::Cow;

use ferrosql::dialects::Dialect;
use ferrosql::template::{
    Arg, Fragment, Param, ParamStyle, Template, TemplateError, join_fragments,
};
use napi::{Error, Result};
use napi_derive::napi;
use serde_json::Value as Json;

use crate::{count, dialect, error_reason, gen_options, thrown};

fn template_err(error: TemplateError) -> Error {
    match error {
        TemplateError::Sql(sql) => thrown(&sql),
        other => bad_arg(other.to_string()),
    }
}

fn bad_arg(message: impl Into<String>) -> Error {
    error_reason("value", message)
}

fn as_str<'a>(value: Option<&'a Json>, wanted: &str) -> Result<&'a str> {
    value.and_then(Json::as_str).ok_or_else(|| bad_arg(wanted))
}

fn as_bool(value: Option<&Json>, wanted: &str) -> Result<bool> {
    value.and_then(Json::as_bool).ok_or_else(|| bad_arg(wanted))
}

fn as_usize(value: Option<&Json>, wanted: &str) -> Result<usize> {
    value
        .and_then(Json::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| bad_arg(wanted))
}

enum OwnedTemplateArg {
    Plain(Arg<'static>),
    List(Vec<OwnedTemplateArg>),
    Fragment(TemplateParts),
}

impl OwnedTemplateArg {
    fn as_arg(&self) -> Arg<'_> {
        match self {
            Self::Plain(arg) => arg.clone(),
            Self::List(items) => Arg::List(items.iter().map(Self::as_arg).collect()),
            Self::Fragment((texts, slots, args)) => {
                let args = args.iter().map(Self::as_arg).collect();
                Arg::Fragment(fragment(texts, slots, args))
            }
        }
    }
}

fn fragment<'a>(
    texts: &'a [String],
    slots: &'a [(String, String)],
    args: Vec<Arg<'a>>,
) -> Fragment<'a> {
    Fragment {
        texts: texts.iter().map(|s| Cow::Borrowed(s.as_str())).collect(),
        slots: slots
            .iter()
            .map(|(n, s)| (Cow::Borrowed(n.as_str()), Cow::Borrowed(s.as_str())))
            .collect(),
        args,
    }
}

/// Every item of the array `value`; `wanted` is the error if it is none.
fn each<T>(
    value: Option<&Json>,
    wanted: &str,
    item: impl Fn(&Json) -> Result<T>,
) -> Result<Vec<T>> {
    let found = value
        .and_then(Json::as_array)
        .ok_or_else(|| bad_arg(wanted))?;
    found.iter().map(item).collect()
}

type TextsAndSlots = (Vec<String>, Vec<(String, String)>);
type TemplateParts = (Vec<String>, Vec<(String, String)>, Vec<OwnedTemplateArg>);

fn parse_texts_and_slots(value: &Json) -> Result<TextsAndSlots> {
    let texts = each(value.get("texts"), "template texts must be an array", |v| {
        as_str(Some(v), "template text must be a string").map(str::to_owned)
    })?;
    let slots = each(
        value.get("slots"),
        "template slots must be an array",
        |pair| {
            let arr = pair
                .as_array()
                .filter(|a| a.len() == 2)
                .ok_or_else(|| bad_arg("template slot must be [name, spec]"))?;
            let name = as_str(arr.first(), "slot name must be a string")?;
            let spec = as_str(arr.get(1), "slot spec must be a string")?;
            Ok((name.to_owned(), spec.to_owned()))
        },
    )?;
    Ok((texts, slots))
}

fn parse_template_parts(value: &Json) -> Result<TemplateParts> {
    let (texts, slots) = parse_texts_and_slots(value)?;
    let wanted = "template args must be an array";
    let args = each(value.get("args"), wanted, parse_template_arg)?;
    Ok((texts, slots, args))
}

fn parse_template_arg(value: &Json) -> Result<OwnedTemplateArg> {
    let kind = as_str(value.get("kind"), "template arg missing kind")?;
    let val = value.get("value");
    let plain = |arg| Ok(OwnedTemplateArg::Plain(arg));
    let text = |wanted: &str| as_str(val, wanted).map(str::to_owned);
    match kind {
        "null" => plain(Arg::Null),
        "bool" => plain(Arg::Bool(as_bool(val, "bool arg needs boolean value")?)),
        "number" => plain(Arg::Number(text("number arg needs decimal string")?)),
        "str" => plain(Arg::Str(text("str arg needs string value")?.into())),
        "bytes" => {
            let bytes = each(val, "bytes arg needs byte array", |b| {
                b.as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(|| bad_arg("bytes element must be 0..=255"))
            })?;
            plain(Arg::Bytes(bytes.into()))
        }
        "date" => plain(Arg::Date(text("date arg needs ISO string")?.into())),
        "datetime" => plain(Arg::DateTime(text("datetime arg needs ISO string")?.into())),
        "bind" => plain(Arg::Bind(as_usize(
            val,
            "bind arg needs non-negative integer index",
        )?)),
        "list" => {
            let items = each(val, "list arg needs array value", parse_template_arg)?;
            Ok(OwnedTemplateArg::List(items))
        }
        "fragment" => {
            let inner = val.ok_or_else(|| bad_arg("fragment arg needs value"))?;
            Ok(OwnedTemplateArg::Fragment(parse_template_parts(inner)?))
        }
        other => Err(bad_arg(format!("unknown template arg kind {other:?}"))),
    }
}

fn with_request<T>(request: &str, fun: impl FnOnce(Json) -> Result<T>) -> Result<T> {
    ferrosql::log::quietly(|| {
        let req =
            serde_json::from_str(request).map_err(|e| bad_arg(format!("invalid request: {e}")))?;
        fun(req)
    })
}

fn prepare<'a>(
    (texts, slots, args): &'a TemplateParts,
    dialect: &Dialect,
) -> Result<(Template, Vec<Arg<'a>>)> {
    let texts: Vec<_> = texts.iter().map(String::as_str).collect();
    let slots: Vec<_> = slots
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    let args: Vec<_> = args.iter().map(OwnedTemplateArg::as_arg).collect();
    Template::prepare(&texts, &slots, &args, dialect).map_err(template_err)
}

#[napi(object)]
pub struct BoundTemplate {
    pub sql: String,
    pub param_order: Vec<u32>,
}

#[napi(object)]
pub struct JoinedTemplate {
    pub texts: Vec<String>,
    pub slots: Vec<Vec<String>>,
    pub arg_indices: Vec<u32>,
}

#[napi(catch_unwind, js_name = "templateJoin")]
pub fn template_join(request: String) -> Result<JoinedTemplate> {
    with_request(&request, |req| {
        let sep = as_str(req.get("sep"), "sep must be a string")?;
        let prefix = as_str(req.get("prefix"), "prefix must be a string")?;
        let wrap = as_bool(req.get("wrap"), "wrap must be a boolean")?;
        let owned_parts = each(req.get("parts"), "parts must be an array", |part| {
            let (texts, slots) = parse_texts_and_slots(part)?;
            let wanted = "argIndices must be an array";
            let indices = each(part.get("argIndices"), wanted, |v| {
                as_usize(Some(v), "argIndex must be a non-negative integer")
            })?;
            Ok((texts, slots, indices))
        })?;
        let fragments: Vec<Fragment<'_>> = owned_parts
            .iter()
            .map(|(texts, slots, indices)| {
                let args = indices.iter().map(|&idx| Arg::Bind(idx)).collect();
                fragment(texts, slots, args)
            })
            .collect();
        let joined = join_fragments(fragments, sep, prefix, wrap).map_err(template_err)?;
        let arg_indices = joined
            .args
            .into_iter()
            .map(|arg| match arg {
                Arg::Bind(idx) => Ok(count(idx)),
                _ => Err(bad_arg("unexpected non-bind arg in joined fragment")),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(JoinedTemplate {
            texts: joined.texts.into_iter().map(Cow::into_owned).collect(),
            slots: joined
                .slots
                .into_iter()
                .map(|(n, s)| vec![n.into_owned(), s.into_owned()])
                .collect(),
            arg_indices,
        })
    })
}

#[napi(catch_unwind, js_name = "templateRender")]
pub fn template_render(request: String) -> Result<String> {
    with_request(&request, |req| {
        let d = dialect(req.get("dialect").and_then(Json::as_str))?;
        let parts = parse_template_parts(&req)?;
        let (template, args) = prepare(&parts, &d)?;
        let options = gen_options(
            req.get("pretty").and_then(Json::as_bool),
            req.get("identify").and_then(Json::as_bool),
            None,
        );
        template.render(&args, options).map_err(template_err)
    })
}

#[napi(catch_unwind, js_name = "templateBind")]
pub fn template_bind(request: String) -> Result<BoundTemplate> {
    with_request(&request, |req| {
        let d = dialect(req.get("dialect").and_then(Json::as_str))?;
        let style = match req.get("paramStyle").and_then(Json::as_str) {
            Some(name) => Some(ParamStyle::parse(name).map_err(template_err)?),
            None => None,
        };
        let parts = parse_template_parts(&req)?;
        let (template, args) = prepare(&parts, &d)?;
        let options = gen_options(
            req.get("pretty").and_then(Json::as_bool),
            req.get("identify").and_then(Json::as_bool),
            None,
        );
        let bound = template.bind(&args, style, options).map_err(template_err)?;
        let param_order = bound
            .params
            .into_iter()
            .map(|p| match p {
                Param::Bind(idx) => Ok(count(idx)),
                _ => Err(bad_arg("unexpected literal bound parameter")),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(BoundTemplate {
            sql: bound.sql,
            param_order,
        })
    })
}
