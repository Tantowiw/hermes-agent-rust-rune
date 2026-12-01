//! Turns `i18n/` (one `locales.json`, and `<layer>/<locale>.json` flat files of key to message)
//! into the catalog `rune_i18n` serves. With the `pseudo` feature a test locale is derived from
//! `en` first: accented, 40% longer, wrapped in marks, its `{{placeholders}}` untouched.

// A build script reads and writes files at build time; it is not part of the program, which the ban
// on file IO in the portable core is about.
#![allow(clippy::disallowed_methods)]

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::{env, fs};

fn main() {
    let source = PathBuf::from("i18n");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    println!("cargo:rerun-if-changed=i18n");
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_PSEUDO");
    let staged = out.join("i18n-src");
    let _ = fs::remove_dir_all(&staged);
    copy(&source, &staged);
    if env::var_os("CARGO_FEATURE_PSEUDO").is_some() {
        add_pseudo(&staged);
    }
    rune_i18n::codegen::generate(&staged, &out).expect("the catalogs generate");
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create dir");
    for entry in fs::read_dir(from).expect("read i18n") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

fn add_pseudo(dir: &Path) {
    let manifest_path = dir.join("locales.json");
    let mut manifest: Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).expect("locales.json")).expect("json");
    manifest["locales"]
        .as_array_mut()
        .expect("locales")
        .push(json!({"id": "pseudo", "tag": "en-XA", "label": "Pseudo"}));
    fs::write(&manifest_path, manifest.to_string()).expect("write locales.json");
    for layer in manifest["layers"].as_array().expect("layers").iter().filter_map(Value::as_str) {
        let en = dir.join(layer).join("en.json");
        let Ok(text) = fs::read_to_string(&en) else { continue };
        let Value::Object(messages) = serde_json::from_str(&text).expect("json") else { continue };
        let pseudo: Map<String, Value> =
            messages.into_iter().filter_map(|(k, v)| Some((k, Value::String(pseudo(v.as_str()?))))).collect();
        fs::write(dir.join(layer).join("pseudo.json"), Value::Object(pseudo).to_string()).expect("write pseudo");
    }
}

/// `Hello {{name}}` → `[Ĥéĺĺó {{name}} xxxx]`: letters accented, about 40% more text, marks at both ends.
fn pseudo(message: &str) -> String {
    let mut out = String::from("[");
    let (mut rest, mut shown) = (message, 0usize);
    while !rest.is_empty() {
        if let Some(open) = rest.strip_prefix("{{") {
            // A placeholder stays as it is.
            let end = open.find("}}").map_or(open.len(), |i| i + 2);
            out.push_str("{{");
            out.push_str(&open[..end]);
            rest = &open[end..];
            continue;
        }
        let c = rest.chars().next().expect("a char");
        out.push(accent(c));
        shown += 1;
        rest = &rest[c.len_utf8()..];
    }
    out.push(' ');
    out.extend(std::iter::repeat_n('x', (shown * 2).div_ceil(5)));
    out.push(']');
    out
}

fn accent(c: char) -> char {
    match c {
        'a' => 'á',
        'e' => 'é',
        'i' => 'í',
        'o' => 'ó',
        'u' => 'ú',
        'c' => 'ç',
        'n' => 'ñ',
        'y' => 'ý',
        'A' => 'Á',
        'E' => 'É',
        'I' => 'Í',
        'O' => 'Ó',
        'U' => 'Ú',
        'C' => 'Ç',
        'N' => 'Ñ',
        other => other,
    }
}
