//! `gen-contract` and `check-drift`: Rust types for the gateway wire, generated from
//! `apps/shared/src/gateway-contract.openrpc.json` (itself generated from the Pydantic contracts
//! in `tui_gateway/contracts/` by `scripts/gen_gateway_contracts.py`).
//!
//! Only what `contract/allowlist.txt` names is generated (plan §2.2.3: incremental coverage);
//! everything else stays callable with `serde_json::Value`. The schemas are Pydantic's, so the
//! generator handles that subset: `type`, `properties`, `required`, `anyOf`, `$ref`, `items`,
//! `enum`, `const`, `additionalProperties`. What it cannot type precisely becomes
//! `serde_json::Value`. Generated structs never deny unknown fields and keep them when the model
//! is open (`additionalProperties`); generated enums carry an `Unrecognized(String)` variant that
//! keeps an unknown value verbatim, so a newer gateway does not break an older client.
//!
//! Known limits (typed as written, not validated): `const` fields are plain `String`/`bool`, so an
//! untagged union cannot tell variants apart by a constant; `oneOf` with a `discriminator` becomes
//! `serde_json::Value`. A near-miss shape in an `anyOf` lands in its `Other(Value)` variant.
//!
//! `gen-contract` writes `crates/hermes-wire/src/generated.rs`; `check-drift` regenerates in
//! memory and fails when the committed file differs (the OpenRPC file or the allowlist moved).

use crate::portable::workspace_root;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

const OPENRPC: &str = "../shared/src/gateway-contract.openrpc.json";
const ALLOWLIST: &str = "contract/allowlist.txt";
const OUTPUT: &str = "crates/hermes-wire/src/generated.rs";
/// The catch-all variant every generated enum gets for values a newer gateway may send.
const FALLBACK_VARIANT: &str = "Unrecognized";

pub(crate) fn gen_contract() -> ExitCode {
    match generate() {
        Ok(code) => match std::fs::write(workspace_root().join(OUTPUT), code) {
            Ok(()) => {
                println!("wrote {OUTPUT}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("cannot write {OUTPUT}: {e}");
                ExitCode::FAILURE
            }
        },
        Err(e) => {
            eprintln!("gen-contract: {e}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn check_drift() -> ExitCode {
    let fresh = match generate() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("check-drift: {e}");
            return ExitCode::FAILURE;
        }
    };
    // A Windows checkout with core.autocrlf may hold CRLF; compare line content only.
    let committed = std::fs::read_to_string(workspace_root().join(OUTPUT)).unwrap_or_default().replace("\r\n", "\n");
    if committed == fresh {
        println!("check-drift: ok ({OUTPUT} matches the OpenRPC catalog and the allowlist)");
        return ExitCode::SUCCESS;
    }
    let first = committed.lines().zip(fresh.lines()).position(|(a, b)| a != b);
    let line = first.unwrap_or_else(|| committed.lines().count().min(fresh.lines().count()));
    println!("check-drift: FAILED: {OUTPUT} is stale; run `cargo xtask gen-contract` and commit the result");
    println!("  first difference at line {}:", line + 1);
    println!("  committed: {}", committed.lines().nth(line).unwrap_or("<end of file>"));
    println!("  generated: {}", fresh.lines().nth(line).unwrap_or("<end of file>"));
    ExitCode::FAILURE
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    Canonical,
    Legacy,
    Event,
    ServerRequest,
}

fn read_allowlist() -> Result<Vec<(Kind, String)>, String> {
    let path = workspace_root().join(ALLOWLIST);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(kind), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(format!("{ALLOWLIST}:{}: expected `<kind> <name>`", n + 1));
        };
        let kind = match kind {
            "canonical" => Kind::Canonical,
            "legacy" => Kind::Legacy,
            "event" => Kind::Event,
            "server-request" => Kind::ServerRequest,
            other => return Err(format!("{ALLOWLIST}:{}: unknown kind {other:?}", n + 1)),
        };
        out.push((kind, name.to_owned()));
    }
    Ok(out)
}

/// A Rust type for a schema.
#[derive(Clone, Debug, PartialEq)]
enum Ty {
    Str,
    Int,
    Num,
    Bool,
    Value,
    Vec(Box<Ty>),
    Map(Box<Ty>),
    Named(String),
    Opt(Box<Ty>),
}

impl Ty {
    fn rust(&self) -> String {
        self.rust_in("")
    }

    /// The type with every generated name qualified by `prefix` (descriptor modules refer to
    /// `super::types::X`, so a descriptor named like its schema cannot shadow it).
    fn rust_in(&self, prefix: &str) -> String {
        match self {
            Ty::Str => "String".into(),
            Ty::Int => "i64".into(),
            Ty::Num => "f64".into(),
            Ty::Bool => "bool".into(),
            Ty::Value => "serde_json::Value".into(),
            Ty::Vec(t) => format!("Vec<{}>", t.rust_in(prefix)),
            Ty::Map(t) => format!("std::collections::BTreeMap<String, {}>", t.rust_in(prefix)),
            Ty::Named(n) if n.contains("::") => n.clone(),
            Ty::Named(n) => format!("{prefix}{n}"),
            Ty::Opt(t) => format!("Option<{}>", t.rust_in(prefix)),
        }
    }

    /// Whether a value of this type holds `name` without indirection (needs a `Box`).
    fn holds_directly(&self, name: &str) -> bool {
        match self {
            Ty::Named(n) => n == name,
            Ty::Opt(t) => t.holds_directly(name),
            _ => false,
        }
    }
}

struct Gen<'a> {
    schemas: &'a Map<String, Value>,
    /// Rust names of every component in the catalog, so an inline type never takes one.
    component_names: BTreeSet<String>,
    /// Emitted item code by type name (sorted output).
    items: BTreeMap<String, String>,
    /// Component schemas still to emit.
    queue: VecDeque<String>,
    seen: BTreeSet<String>,
    /// Event payload types (by Rust name): kept open whatever their schema says (see
    /// [`Gen::structure`]).
    open: BTreeSet<String>,
}

fn pascal(s: &str) -> String {
    let mut out = String::new();
    for part in s.split(|c: char| !c.is_ascii_alphanumeric()).filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, 'V');
    }
    out
}

/// Strict and reserved keywords that can be raw identifiers (`r#type`).
const KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "do", "dyn", "else", "enum",
    "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "macro", "match", "mod", "move",
    "mut", "override", "priv", "pub", "ref", "return", "static", "struct", "trait", "true", "try", "type", "typeof",
    "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];
/// Keywords that cannot be raw identifiers: these get a trailing underscore instead.
const NOT_RAW: &[&str] = &["self", "Self", "super", "crate"];

/// A type or variant name, safe from `Self` and friends.
fn type_ident(s: &str) -> String {
    let p = pascal(s);
    if NOT_RAW.contains(&p.as_str()) { format!("{p}_") } else { p }
}

fn field_ident(prop: &str) -> String {
    let mut out = String::new();
    for (i, c) in prop.chars().enumerate() {
        if c.is_ascii_alphanumeric() || c == '_' {
            if c.is_ascii_uppercase() && i > 0 && !out.ends_with('_') {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, 'f');
    }
    if NOT_RAW.contains(&out.as_str()) {
        format!("{out}_")
    } else if KEYWORDS.contains(&out.as_str()) {
        format!("r#{out}")
    } else {
        out
    }
}

/// Whether a declared field holds a credential the logs must never print: a password, a vault
/// secret, a token or an API key (by field name), or the `value` of an API-key or secret call.
fn is_secret_field(struct_name: &str, prop: &str) -> bool {
    const NAMES: [&str; 8] =
        ["password", "passphrase", "secret", "token", "access_token", "refresh_token", "api_key", "bearer_token"];
    NAMES.contains(&prop) || (prop == "value" && (struct_name.contains("ApiKey") || struct_name.contains("Secret")))
}

fn doc(item: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(d) = item.get("description").and_then(Value::as_str) {
        lines.extend(d.lines().map(str::trim_end).map(str::to_owned));
    }
    lines.iter().map(|l| if l.is_empty() { "///\n".to_owned() } else { format!("/// {l}\n") }).collect()
}

impl<'a> Gen<'a> {
    fn new(schemas: &'a Map<String, Value>) -> Self {
        let component_names = schemas.keys().map(|k| type_ident(k)).collect();
        Gen {
            schemas,
            component_names,
            items: BTreeMap::new(),
            queue: VecDeque::new(),
            seen: BTreeSet::new(),
            open: BTreeSet::new(),
        }
    }

    fn reference(&mut self, r: &str) -> Ty {
        let name = r.rsplit('/').next().unwrap_or(r);
        let rust = type_ident(name);
        if self.seen.insert(name.to_owned()) {
            self.queue.push_back(name.to_owned());
        }
        Ty::Named(rust)
    }

    /// The type of `schema`; `ctx` names any inline struct or enum it needs.
    fn ty(&mut self, schema: &Value, ctx: &str) -> Ty {
        if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
            return self.reference(r);
        }
        if let Some(any) = schema.get("anyOf").and_then(Value::as_array) {
            let nullable = any.iter().any(|s| s.get("type").and_then(Value::as_str) == Some("null"));
            let rest: Vec<&Value> =
                any.iter().filter(|s| s.get("type").and_then(Value::as_str) != Some("null")).collect();
            let inner = match rest.as_slice() {
                [one] => self.ty(one, ctx),
                many if many.iter().all(|s| s.get("$ref").is_some()) => {
                    let name = self.unique(ctx);
                    self.emit_untagged(&name, schema, many);
                    Ty::Named(name)
                }
                many if many.iter().all(|s| {
                    s.get("type").and_then(Value::as_str) == Some("string")
                        || s.get("const").is_some_and(Value::is_string)
                }) =>
                {
                    Ty::Str
                }
                many if many
                    .iter()
                    .all(|s| matches!(s.get("type").and_then(Value::as_str), Some("number" | "integer"))) =>
                {
                    Ty::Num
                }
                _ => Ty::Value,
            };
            return if nullable { Ty::Opt(Box::new(inner)) } else { inner };
        }
        if let Some(values) = schema.get("enum").and_then(Value::as_array)
            && values.iter().all(Value::is_string)
        {
            return self.enumeration(ctx, schema, values);
        }
        if schema.get("const").is_some_and(Value::is_string) {
            return Ty::Str;
        }
        match schema.get("type") {
            Some(Value::String(t)) => self.typed(t, schema, ctx),
            Some(Value::Array(types)) => {
                let nullable = types.iter().any(|t| t == "null");
                let rest: Vec<&str> = types.iter().filter_map(Value::as_str).filter(|t| *t != "null").collect();
                let inner = match rest.as_slice() {
                    [one] => self.typed(one, schema, ctx),
                    many if many.iter().all(|t| matches!(*t, "number" | "integer")) => Ty::Num,
                    _ => Ty::Value,
                };
                if nullable { Ty::Opt(Box::new(inner)) } else { inner }
            }
            _ => Ty::Value,
        }
    }

    fn typed(&mut self, t: &str, schema: &Value, ctx: &str) -> Ty {
        match t {
            "string" => Ty::Str,
            "integer" => Ty::Int,
            "number" => Ty::Num,
            "boolean" => Ty::Bool,
            "array" => {
                let item = schema.get("items").cloned().unwrap_or(Value::Null);
                Ty::Vec(Box::new(self.ty(&item, &format!("{ctx}Item"))))
            }
            "object" => {
                if schema.get("properties").and_then(Value::as_object).is_some_and(|p| !p.is_empty()) {
                    let name = self.unique(ctx);
                    self.structure(&name, schema);
                    Ty::Named(name)
                } else if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
                    // `{}` and nothing else: the shared empty params type.
                    Ty::Named("crate::Empty".into())
                } else if let Some(extra) = schema.get("additionalProperties").filter(|v| v.is_object()) {
                    Ty::Map(Box::new(self.ty(extra, &format!("{ctx}Value"))))
                } else {
                    Ty::Value
                }
            }
            _ => Ty::Value,
        }
    }

    /// An inline type name that collides with nothing emitted or queued.
    fn unique(&self, ctx: &str) -> String {
        let taken = |n: &str| self.items.contains_key(n) || self.component_names.contains(n);
        let mut name = ctx.to_owned();
        while taken(&name) {
            name.push_str("Inline");
        }
        name
    }

    fn enumeration(&mut self, ctx: &str, schema: &Value, values: &[Value]) -> Ty {
        let name = self.unique(ctx);
        self.emit_enum(&name, schema, values);
        Ty::Named(name)
    }

    /// Define component `name` under exactly that name: a struct, an enum, or a type alias.
    fn define(&mut self, name: &str, schema: &Value) {
        let has_props = schema.get("properties").and_then(Value::as_object).is_some_and(|p| !p.is_empty());
        let values = schema.get("enum").and_then(Value::as_array).filter(|v| v.iter().all(Value::is_string));
        let refs: Option<Vec<Value>> = schema
            .get("anyOf")
            .and_then(Value::as_array)
            .filter(|any| any.len() > 1 && any.iter().all(|s| s.get("$ref").is_some()))
            .cloned();
        if has_props && schema.get("anyOf").is_none() {
            self.structure(name, schema);
        } else if let Some(refs) = refs {
            let refs: Vec<&Value> = refs.iter().collect();
            self.emit_untagged(name, schema, &refs);
        } else if let Some(values) = values {
            let values = values.clone();
            self.emit_enum(name, schema, &values);
        } else {
            let ty = self.ty(schema, &format!("{name}Inner"));
            self.items.insert(name.to_owned(), format!("{}pub type {name} = {};\n", doc(schema), ty.rust()));
        }
    }

    /// `anyOf` of component references: an untagged enum. serde tries variants in order and
    /// generated structs accept unknown fields, so the variant with the most required fields goes
    /// first (the most specific shape wins); `Other` keeps anything unmatched.
    fn emit_untagged(&mut self, name: &str, schema: &Value, refs: &[&Value]) {
        self.items.insert(name.to_owned(), String::new());
        let mut variants: Vec<(usize, String)> = refs
            .iter()
            .filter_map(|r| r.get("$ref").and_then(Value::as_str))
            .map(|r| {
                let component = r.rsplit('/').next().unwrap_or(r);
                let required = self
                    .schemas
                    .get(component)
                    .and_then(|s| s.get("required"))
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                let ty = self.reference(r).rust();
                (required, ty)
            })
            .collect();
        variants.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut code = doc(schema);
        code.push_str("#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]\n#[serde(untagged)]\n");
        let _ = writeln!(code, "pub enum {name} {{");
        for (_, ty) in &variants {
            let _ = writeln!(code, "    {ty}({ty}),");
        }
        code.push_str("    /// A shape this client does not know yet.\n    Other(serde_json::Value),\n}\n");
        self.items.insert(name.to_owned(), code);
    }

    fn emit_enum(&mut self, name: &str, schema: &Value, values: &[Value]) {
        let mut code = doc(schema);
        code.push_str("#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]\n");
        let _ = writeln!(code, "pub enum {name} {{");
        // The fallback's name is reserved first, so a wire value such as "unrecognized" gets a
        // suffixed variant instead of colliding with it.
        let mut used = BTreeSet::from([FALLBACK_VARIANT.to_owned()]);
        for v in values.iter().filter_map(Value::as_str) {
            let mut variant = type_ident(v);
            while !used.insert(variant.clone()) {
                variant.push('_');
            }
            let _ = writeln!(code, "    #[serde(rename = {v:?})]\n    {variant},");
        }
        // Keeps the string, so a value the server offered (an approval choice, a config option)
        // can be sent back unchanged.
        code.push_str("    /// A value this client does not know yet (a newer gateway), kept verbatim.\n");
        let _ = writeln!(code, "    #[serde(untagged)]\n    {FALLBACK_VARIANT}(String),\n}}");
        self.items.insert(name.to_owned(), code);
    }

    fn structure(&mut self, name: &str, schema: &Value) {
        // Reserve the name first so recursive references see it as taken.
        self.items.insert(name.to_owned(), String::new());
        let required: BTreeSet<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|r| r.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let empty = Map::new();
        let props = schema.get("properties").and_then(Value::as_object).unwrap_or(&empty);
        let mut fields = String::new();
        let mut all_optional = true;
        let mut idents = BTreeSet::new();
        // `(ident, secret)` of each declared field, for a hand-written `Debug` when one is secret.
        let mut printed: Vec<(String, bool)> = Vec::new();
        for (prop, sub) in props {
            let mut ident = field_ident(prop);
            while !idents.insert(ident.clone()) {
                ident.push('_');
            }
            let mut ty = self.ty(sub, &format!("{name}{}", pascal(prop)));
            let is_required = required.contains(prop.as_str());
            let mut attrs = Vec::new();
            if ident.trim_start_matches("r#") != prop {
                attrs.push(format!("rename = {prop:?}"));
            }
            if !is_required {
                if !matches!(ty, Ty::Opt(_)) {
                    ty = Ty::Opt(Box::new(ty));
                }
                attrs.push("default".into());
                attrs.push("skip_serializing_if = \"Option::is_none\"".into());
            } else {
                all_optional = false;
                if matches!(ty, Ty::Opt(_)) {
                    // Required but nullable: always sent, `null` allowed.
                    attrs.push("default".into());
                }
            }
            let mut rust = ty.rust();
            if ty.holds_directly(name) {
                rust = rust.replacen(name, &format!("Box<{name}>"), 1);
            }
            fields.push_str(&doc(sub));
            if !attrs.is_empty() {
                let _ = writeln!(fields, "    #[serde({})]", attrs.join(", "));
            }
            let _ = writeln!(fields, "    pub {ident}: {rust},");
            printed.push((ident.clone(), is_secret_field(name, prop)));
        }
        // An open model (`additionalProperties: true`, or a schema for the extra values) keeps the
        // keys it does not declare: the authority sends some (`session.info`'s `revision`). So
        // does every event payload: the publishers add keys the Pydantic schemas lack (recorded:
        // `message.complete`'s `admission_id`/`content`/`outcome`, `tool.start`'s `tool_call_id`
        // and `tool_name`), and a typed view must not drop what the transcript pairs tools by.
        let extra = match schema.get("additionalProperties") {
            Some(Value::Bool(true)) => Some(Ty::Value),
            Some(extra @ Value::Object(_)) => Some(self.ty(extra, &format!("{name}Extra"))),
            _ if self.open.contains(name) => Some(Ty::Value),
            _ => None,
        };
        let mut extra_ident = None;
        if let Some(extra) = extra {
            let mut ident = "extra".to_owned();
            while !idents.insert(ident.clone()) {
                ident.push('_');
            }
            extra_ident = Some(ident.clone());
            fields.push_str("    /// Keys the schema does not declare (an open model).\n");
            let _ = writeln!(
                fields,
                "    #[serde(flatten)]\n    pub {ident}: std::collections::BTreeMap<String, {}>,",
                extra.rust()
            );
        }
        let mut code = doc(schema);
        let derive_default = if all_optional { ", Default" } else { "" };
        // A struct that carries a password, a vault secret or an API key prints those as
        // `<redacted>` (logs print `Debug`); every other struct derives it.
        let secret = printed.iter().any(|(_, s)| *s);
        let debug = if secret { "" } else { "Debug, " };
        let _ =
            writeln!(code, "#[derive(Clone, {debug}PartialEq{derive_default}, serde::Serialize, serde::Deserialize)]");
        let _ = write!(code, "pub struct {name} {{\n{fields}}}\n");
        if secret {
            let _ = writeln!(code, "impl std::fmt::Debug for {name} {{");
            let _ = writeln!(code, "    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{");
            let _ = writeln!(code, "        f.debug_struct({name:?})");
            for (ident, is_secret) in &printed {
                let bare = ident.trim_start_matches("r#");
                if *is_secret {
                    let _ = writeln!(code, "            .field({bare:?}, &format_args!(\"<redacted>\"))");
                } else {
                    let _ = writeln!(code, "            .field({bare:?}, &self.{ident})");
                }
            }
            if let Some(extra) = &extra_ident {
                // Undeclared keys may be anything: their names only.
                let _ = writeln!(code, "            .field(\"extra\", &self.{extra}.keys().collect::<Vec<_>>())");
            }
            let _ = writeln!(code, "            .finish()\n    }}\n}}");
        }
        self.items.insert(name.to_owned(), code);
    }

    fn drain(&mut self) -> Result<(), String> {
        while let Some(component) = self.queue.pop_front() {
            let schema = self.schemas.get(&component).ok_or_else(|| format!("missing schema {component}"))?.clone();
            self.define(&type_ident(&component), &schema);
        }
        Ok(())
    }
}

/// The single schema of a method's `params` (or an event's payload) or `result`.
fn single_schema(entry: &Value, key: &str) -> Result<Option<Value>, String> {
    match key {
        "params" => match entry.get("params").and_then(Value::as_array).map(Vec::as_slice) {
            None | Some([]) => Ok(None),
            Some([one]) => Ok(one.get("schema").cloned()),
            Some(many) => Err(format!(
                "{} has {} params; the generator expects one params object",
                entry.get("name").and_then(Value::as_str).unwrap_or("?"),
                many.len()
            )),
        },
        _ => Ok(entry.get(key).and_then(|r| r.get("schema")).cloned()),
    }
}

/// A descriptor's params/result/payload type, qualified so it never resolves to the descriptor.
fn descriptor_ty(g: &mut Gen<'_>, entry: &Value, key: &str, ctx: &str) -> Result<String, String> {
    Ok(match single_schema(entry, key)? {
        Some(schema) => g.ty(&schema, ctx).rust_in("super::types::"),
        None if key == "params" => "crate::Empty".into(),
        None => "serde_json::Value".into(),
    })
}

fn generate() -> Result<String, String> {
    let root = workspace_root();
    let path = root.join(OPENRPC);
    let doc: Value = serde_json::from_str(
        &std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?,
    )
    .map_err(|e| format!("cannot parse {}: {e}", path.display()))?;
    let schemas = doc["components"]["schemas"].as_object().ok_or("OpenRPC file has no components.schemas")?;
    let list = |key: &str| -> BTreeMap<String, Value> {
        doc.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| Some((m.get("name")?.as_str()?.to_owned(), m.clone())))
            .collect()
    };
    let canonical = list("x-canonical-methods");
    let legacy = list("methods");
    let events = list("x-notifications");
    let server_requests = list("x-server-requests");

    let mut g = Gen::new(schemas);
    let mut modules: BTreeMap<Kind, String> = BTreeMap::new();
    let mut listed = BTreeSet::new();
    for (kind, name) in read_allowlist()? {
        if !listed.insert((kind, name.clone())) {
            return Err(format!("{ALLOWLIST}: {name} is listed twice"));
        }
        let (catalog, label) = match kind {
            Kind::Canonical => (&canonical, "x-canonical-methods"),
            Kind::Legacy => (&legacy, "methods"),
            Kind::Event => (&events, "x-notifications"),
            Kind::ServerRequest => (&server_requests, "x-server-requests"),
        };
        let entry = catalog.get(&name).ok_or_else(|| format!("{name} is not in the OpenRPC {label}"))?;
        let ident = pascal(&name);
        let summary = entry.get("summary").and_then(Value::as_str).filter(|s| !s.is_empty());
        let mut code = String::new();
        if let Some(s) = summary {
            for line in s.lines() {
                let _ = writeln!(code, "/// {}", line.trim_end());
            }
        }
        match kind {
            Kind::Canonical | Kind::Legacy | Kind::ServerRequest => {
                let params = descriptor_ty(&mut g, entry, "params", &format!("{ident}Params"))?;
                let result = descriptor_ty(&mut g, entry, "result", &format!("{ident}Result"))?;
                let _ = write!(
                    code,
                    "#[derive(Clone, Copy, Debug)]\npub struct {ident};\nimpl crate::Method for {ident} {{\n    \
                     const NAME: &'static str = {name:?};\n    type Params = {params};\n    type Result = {result};\n}}\n"
                );
            }
            Kind::Event => {
                // The payload struct, a component or inline, is open (`Gen::structure`).
                let inline = format!("{ident}Payload");
                match single_schema(entry, "params")?.as_ref().and_then(|s| s.get("$ref")).and_then(Value::as_str) {
                    Some(r) => g.open.insert(type_ident(r.rsplit('/').next().unwrap_or(r))),
                    // The name the inline struct will get (`unique` renames a taken one).
                    None => g.open.insert(g.unique(&inline)),
                };
                let payload = descriptor_ty(&mut g, entry, "params", &inline)?;
                let payload = if payload == "crate::Empty" { "serde_json::Value".to_owned() } else { payload };
                let _ = write!(
                    code,
                    "#[derive(Clone, Copy, Debug)]\npub struct {ident};\nimpl crate::EventKind for {ident} {{\n    \
                     const TYPE: &'static str = {name:?};\n    type Payload = {payload};\n}}\n"
                );
            }
        }
        modules.entry(kind).or_default().push_str(&code);
    }
    g.drain()?;

    let mut out = String::from(
        "// @generated by `cargo xtask gen-contract` from apps/shared/src/gateway-contract.openrpc.json\n\
         // and apps/desktop-rune/contract/allowlist.txt. Do not edit; regenerate instead.\n\n",
    );
    let module_doc = |kind: Kind| match kind {
        Kind::Canonical => ("canonical", "Methods the session authority serves (`x-canonical-methods`)."),
        Kind::Legacy => ("legacy", "Methods answered by the older `tui_gateway/server.py` handlers (`methods`)."),
        Kind::Event => ("events", "Gateway event payloads (`x-notifications`), keyed by `type`."),
        Kind::ServerRequest => ("server_requests", "Requests the gateway sends to the client (`x-server-requests`)."),
    };
    for (kind, code) in &modules {
        let (name, about) = module_doc(*kind);
        let _ = write!(out, "/// {about}\npub mod {name} {{\n{code}}}\n\n");
    }
    out.push_str("/// Schemas the allowlisted entries reference.\n#[allow(clippy::all)]\npub mod types {\n");
    for code in g.items.values() {
        out.push_str(code);
        out.push('\n');
    }
    out.push_str("}\n");
    rustfmt(&out)
}

/// Format generated code with the workspace's rustfmt settings.
fn rustfmt(code: &str) -> Result<String, String> {
    let root = workspace_root();
    let mut child = Command::new("rustfmt")
        .current_dir(&root)
        .args(["--edition", "2024", "--emit", "stdout", "--config-path"])
        .arg(PathBuf::from("rustfmt.toml"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run rustfmt: {e}"))?;
    child
        .stdin
        .take()
        .ok_or("rustfmt has no stdin")?
        .write_all(code.as_bytes())
        .map_err(|e| format!("cannot feed rustfmt: {e}"))?;
    let out = child.wait_with_output().map_err(|e| format!("rustfmt failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("rustfmt rejected the generated code:\n{}", String::from_utf8_lossy(&out.stderr)));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("rustfmt output is not UTF-8: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pascal_names_are_valid_rust_types() {
        assert_eq!(pascal("session.events.since"), "SessionEventsSince");
        assert_eq!(pascal("always_for_tool"), "AlwaysForTool");
        assert_eq!(pascal("4k"), "V4k");
        assert_eq!(pascal(""), "V");
        assert_eq!(type_ident("self"), "Self_");
        assert_eq!(type_ident("crate"), "Crate", "only exact keywords are escaped");
    }

    #[test]
    fn field_idents_escape_keywords_and_odd_characters() {
        assert_eq!(field_ident("type"), "r#type");
        assert_eq!(field_ident("try"), "r#try");
        assert_eq!(field_ident("self"), "self_");
        assert_eq!(field_ident("super"), "super_");
        assert_eq!(field_ident("sessionId"), "session_id");
        assert_eq!(field_ident("x-request-id"), "x_request_id");
        assert_eq!(field_ident("2fa"), "f2fa");
    }

    #[test]
    fn untagged_unions_put_the_most_specific_variant_first() {
        let schemas: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "Loose": {"type": "object", "properties": {"a": {"type": "string"}}},
            "Strict": {"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "integer"}},
                       "required": ["a", "b"]},
            "Either": {"anyOf": [{"$ref": "#/components/schemas/Loose"}, {"$ref": "#/components/schemas/Strict"}]}
        }))
        .unwrap_or_default();
        let mut g = Gen::new(&schemas);
        g.define("Either", &schemas["Either"]);
        let code = &g.items["Either"];
        let strict = code.find("Strict(Strict)").unwrap_or(usize::MAX);
        let loose = code.find("Loose(Loose)").unwrap_or(0);
        assert!(strict < loose, "{code}");
        assert!(code.contains("Other(serde_json::Value)"));
    }

    #[test]
    fn open_models_keep_their_extra_keys() {
        let schemas: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "Open": {"type": "object", "additionalProperties": true, "properties": {"a": {"type": "string"}}}
        }))
        .unwrap_or_default();
        let mut g = Gen::new(&schemas);
        g.define("Open", &schemas["Open"]);
        assert!(g.items["Open"].contains("#[serde(flatten)]"), "{}", g.items["Open"]);
    }

    #[test]
    fn event_payloads_keep_the_keys_their_schema_omits() {
        let schemas: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "Closed": {"type": "object", "additionalProperties": false, "properties": {"a": {"type": "string"}}}
        }))
        .unwrap_or_default();
        let mut g = Gen::new(&schemas);
        g.define("Closed", &schemas["Closed"]);
        assert!(!g.items["Closed"].contains("flatten"), "a closed result stays closed");
        let mut g = Gen::new(&schemas);
        g.open.insert("Closed".into());
        g.define("Closed", &schemas["Closed"]);
        assert!(g.items["Closed"].contains("#[serde(flatten)]"), "{}", g.items["Closed"]);
    }

    #[test]
    fn inline_types_never_take_a_component_name() {
        let schemas: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "HolderMode": {"type": "string", "enum": ["x"]},
            "Holder": {"type": "object", "properties": {"mode": {"type": "string", "enum": ["a", "b"]}}}
        }))
        .unwrap_or_default();
        let mut g = Gen::new(&schemas);
        g.define("Holder", &schemas["Holder"]);
        assert!(g.items.contains_key("HolderModeInline"), "{:?}", g.items.keys().collect::<Vec<_>>());
        assert!(!g.items.contains_key("HolderMode"), "the component's name stays free for the component");
    }
}
