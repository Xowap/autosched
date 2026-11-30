//! The OpenCode configuration file the work-report plugin is enabled in
//! (`docs/spec/05-work-reports.md` §3).
//!
//! OpenCode installs and updates package plugins itself. The application only
//! has to say *which* package to load, in the `plugins` array of the machine's
//! global `opencode.json(c)`:
//!
//! ```jsonc
//! {
//!   "plugins": [
//!     {
//!       "package": "github:Xowap/autosched#main::path:plugins/work-report",
//!       "options": { "machine": "zbook", "dir": "…", "credentials": "…" }
//!     }
//!   ]
//! }
//! ```
//!
//! Editing that file has one hard rule: **everything else in it stays
//! byte-for-byte as the user wrote it**. The file holds the user's MCP servers,
//! model choices and (often) their tokens, and OpenCode itself only needs valid
//! JSON. So this module edits the text instead of re-serialising the parsed
//! document: it adds or replaces one array element and leaves every other
//! character alone. Comments and trailing commas are *not* edited — a JSONC
//! file is refused with the entry to paste, because preserving them would mean
//! rewriting the whole file.

use serde_json::{Value, json};

use crate::error::{Error, Result};

/// The package OpenCode loads (spec 05 §3): the plugin of this repository, on
/// the branch OpenCode follows and updates from.
pub const PLUGIN_PACKAGE: &str = "github:Xowap/autosched#main::path:plugins/work-report";

/// Every plugin entry of this application starts with this prefix; an entry
/// that does is ours and is updated in place instead of appended.
const PACKAGE_PREFIX: &str = "github:Xowap/autosched";

/// What the plugin is told when OpenCode loads it (spec 05 §3 options).
///
/// The three values are the ones the application knows better than the plugin
/// does: the name of the machine, where its reports go, and where its upload
/// credentials are. Leaving them out would make the plugin guess from the host
/// name and the XDG defaults, which is exactly what the Settings window may
/// have overridden.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginOptions {
    /// `machine`: the name this machine has in Settings.
    pub machine: String,
    /// `dir`: the machine's work-report directory (heartbeat and backfill).
    pub dir: String,
    /// `credentials`: the upload credentials file (spec 05 §3a).
    pub credentials: String,
}

impl PluginOptions {
    /// The `options` object of a plugin entry.
    fn to_json(&self) -> Value {
        json!({
            "machine": self.machine,
            "dir": self.dir,
            "credentials": self.credentials,
        })
    }
}

/// Add `options` to the plugin entry of `config`, replacing the entry this
/// application wrote before, and return the new text with whether it changed.
///
/// `config` is the text of an `opencode.json`. It must be plain JSON: a file
/// with comments or trailing commas is refused, and the message carries the
/// entry to add by hand. The returned text keeps every byte of `config` except
/// the `plugins` array element that is added or replaced.
pub fn upsert_plugin(config: &str, options: &PluginOptions) -> Result<(String, bool)> {
    let document: Value = serde_json::from_str(config).map_err(|error| {
        Error::Config(format!(
            "the OpenCode config is not plain JSON ({error}); add this plugin entry by hand: {}",
            entry_json(options)
        ))
    })?;
    if !document.is_object() {
        return Err(Error::Config(
            "the OpenCode config is not a JSON object".to_owned(),
        ));
    }

    let entry = entry_json(options);
    let updated = match top_level_value_span(config, "plugins") {
        Some(span) => {
            let value: Value = serde_json::from_str(&config[span.0..span.1])
                .expect("the config parsed as JSON just above");
            if !value.is_array() {
                return Err(Error::Config(
                    "the OpenCode config's `plugins` is not an array".to_owned(),
                ));
            }
            let elements = array_elements(config, span);
            match matching_element(config, &elements) {
                Some(ours) => replace_element(config, ours, &entry)?,
                None if elements.is_empty() => insert_into_empty_array(config, span, &entry),
                None => append_element(config, &elements, &entry),
            }
        }
        None => insert_key(config, &entry)?,
    };
    let changed = updated != config;
    Ok((updated, changed))
}

/// The package of the plugin entry `config` enables, when it enables ours.
///
/// A string entry (`"github:Xowap/autosched#main::path:plugins/work-report"`)
/// and an object entry (`{ "package": … }`) both count. Anything that is not
/// plain JSON is an error: the caller has to say it cannot read the config, not
/// pretend the plugin is missing.
pub fn configured_plugin(config: &str) -> Result<Option<String>> {
    let document: Value = serde_json::from_str(config).map_err(|error| {
        Error::Config(format!(
            "the OpenCode config is not plain JSON ({error}); the plugin cannot be read from it"
        ))
    })?;
    let plugins = match document.get("plugins") {
        Some(plugins) => plugins.as_array().ok_or_else(|| {
            Error::Config("the OpenCode config's `plugins` is not an array".to_owned())
        })?,
        None => return Ok(None),
    };
    for plugin in plugins {
        let package = match plugin {
            Value::String(package) => Some(package.as_str()),
            Value::Object(entry) => entry.get("package").and_then(Value::as_str),
            _ => None,
        };
        if let Some(package) = package
            && package.starts_with(PACKAGE_PREFIX)
        {
            return Ok(Some(package.to_owned()));
        }
    }
    Ok(None)
}

/// The plugin entry as one line of JSON (the text that is added or replaced).
fn entry_json(options: &PluginOptions) -> String {
    serde_json::to_string(&json!({
        "package": PLUGIN_PACKAGE,
        "options": options.to_json(),
    }))
    .expect("a plugin entry serialises")
}

/// The span of the value of top-level `key`, when the root object has one.
///
/// A hand-rolled scan because the value's text is what is edited: `serde_json`
/// knows the value, not where the user wrote it. Strings and nesting are
/// honoured, so a `"plugins"` inside an MCP server's configuration is not
/// mistaken for the top-level key.
fn top_level_value_span(text: &str, key: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut expect_key = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let start = i + 1;
                let mut j = start;
                let mut escaped = false;
                while j < bytes.len() {
                    match bytes[j] {
                        _ if escaped => escaped = false,
                        b'\\' => escaped = true,
                        b'"' => break,
                        _ => {}
                    }
                    j += 1;
                }
                if depth == 1 && expect_key && &text[start..j] == key {
                    let mut after = j + 1;
                    while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                        after += 1;
                    }
                    if bytes.get(after) != Some(&b':') {
                        return None;
                    }
                    let mut start_value = after + 1;
                    while start_value < bytes.len() && bytes[start_value].is_ascii_whitespace() {
                        start_value += 1;
                    }
                    return Some((start_value, value_end(text, start_value)));
                }
                expect_key = false;
                i = j + 1;
            }
            b'{' => {
                if depth == 0 {
                    expect_key = true;
                }
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = depth.checked_sub(1)?;
                i += 1;
            }
            b',' if depth == 1 => {
                expect_key = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// The end (exclusive) of the JSON value that starts at `start`.
fn value_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    match bytes[start] {
        b'"' => {
            let mut i = start + 1;
            let mut escaped = false;
            while i < bytes.len() {
                match bytes[i] {
                    _ if escaped => escaped = false,
                    b'\\' => escaped = true,
                    b'"' => return i + 1,
                    _ => {}
                }
                i += 1;
            }
            bytes.len()
        }
        b'{' | b'[' => {
            let open = bytes[start];
            let close = match open {
                b'{' => b'}',
                _ => b']',
            };
            let mut depth = 0usize;
            let mut i = start;
            while i < bytes.len() {
                match bytes[i] {
                    b'"' => {
                        i += 1;
                        let mut escaped = false;
                        while i < bytes.len() {
                            match bytes[i] {
                                _ if escaped => escaped = false,
                                b'\\' => escaped = true,
                                b'"' => break,
                                _ => {}
                            }
                            i += 1;
                        }
                    }
                    byte if byte == open => depth += 1,
                    byte if byte == close => {
                        depth -= 1;
                        if depth == 0 {
                            return i + 1;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            bytes.len()
        }
        _ => {
            let mut i = start;
            while i < bytes.len()
                && !matches!(bytes[i], b',' | b']' | b'}' | b' ' | b'\t' | b'\r' | b'\n')
            {
                i += 1;
            }
            i
        }
    }
}

/// The first element of `elements` that is our plugin entry.
fn matching_element(text: &str, elements: &[(usize, usize)]) -> Option<(usize, usize)> {
    elements.iter().copied().find(|(start, end)| {
        let value: Value = serde_json::from_str(&text[*start..*end]).unwrap_or(Value::Null);
        let package = match &value {
            Value::String(package) => Some(package.as_str()),
            Value::Object(entry) => entry.get("package").and_then(Value::as_str),
            _ => None,
        };
        package.is_some_and(|package| package.starts_with(PACKAGE_PREFIX))
    })
}

/// The spans of every element of the array whose brackets are `span`.
fn array_elements(text: &str, span: (usize, usize)) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut elements: Vec<(usize, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    let close = span.1 - 1;
    let mut i = span.0 + 1;
    while i < close {
        match bytes[i] {
            b'"' => {
                start.get_or_insert(i);
                i += 1;
                let mut escaped = false;
                while i < close {
                    match bytes[i] {
                        _ if escaped => escaped = false,
                        b'\\' => escaped = true,
                        b'"' => break,
                        _ => {}
                    }
                    i += 1;
                }
            }
            b'{' | b'[' => {
                start.get_or_insert(i);
                depth += 1;
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                if let Some(start) = start.take() {
                    elements.push((start, trim_end(text, start, i)));
                }
            }
            byte if byte.is_ascii_whitespace() => {}
            _ => {
                start.get_or_insert(i);
            }
        }
        i += 1;
    }
    if let Some(start) = start {
        elements.push((start, trim_end(text, start, close)));
    }
    elements
}

/// `end` moved back over the whitespace that follows an element.
fn trim_end(text: &str, start: usize, end: usize) -> usize {
    let mut end = end;
    while end > start && text.as_bytes()[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    end
}

/// `config` with `entry` appended to the non-empty `plugins` array whose
/// elements are `elements`.
fn append_element(config: &str, elements: &[(usize, usize)], entry: &str) -> String {
    let end = elements
        .last()
        .map(|(_, end)| *end)
        .expect("a non-empty array has a last element");
    let separator = match config[..end].contains('\n') {
        true => ",\n    ",
        false => ", ",
    };
    let mut out = String::with_capacity(config.len() + entry.len() + separator.len());
    out.push_str(&config[..end]);
    out.push_str(separator);
    out.push_str(entry);
    out.push_str(&config[end..]);
    out
}

/// `config` with `entry` as the only element of its empty `plugins` array.
fn insert_into_empty_array(config: &str, span: (usize, usize), entry: &str) -> String {
    let start = span.0 + 1;
    let mut out = String::with_capacity(config.len() + entry.len());
    out.push_str(&config[..start]);
    out.push_str(entry);
    out.push_str(&config[start..]);
    out
}

/// `config` with the element at `span` replaced by `entry`.
fn replace_element(config: &str, span: (usize, usize), entry: &str) -> Result<String> {
    let replaced: Value = serde_json::from_str(&config[span.0..span.1])
        .expect("the element parsed as JSON just before");
    let replacement: Value =
        serde_json::from_str(entry).expect("the plugin entry is JSON by construction");
    if replaced == replacement {
        return Ok(config.to_owned());
    }
    let mut out = String::with_capacity(config.len() + entry.len());
    out.push_str(&config[..span.0]);
    out.push_str(entry);
    out.push_str(&config[span.1..]);
    Ok(out)
}

/// `config` with a `plugins` array holding `entry`, when it had no such key.
fn insert_key(config: &str, entry: &str) -> Result<String> {
    let open = config
        .find('{')
        .ok_or_else(|| Error::Config("the OpenCode config has no opening brace".to_owned()))?;
    let close = config
        .rfind('}')
        .ok_or_else(|| Error::Config("the OpenCode config has no closing brace".to_owned()))?;
    let member = format!("  \"plugins\": [\n    {entry}\n  ]");
    let mut out = String::with_capacity(config.len() + member.len() + 4);
    if config[open + 1..close].trim().is_empty() {
        out.push_str(&config[..open + 1]);
        out.push('\n');
        out.push_str(&member);
        out.push('\n');
        out.push_str(&config[close..]);
    } else {
        let content_end = config[..close].trim_end().len();
        out.push_str(&config[..content_end]);
        out.push_str(",\n");
        out.push_str(&member);
        out.push_str(&config[content_end..]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn options(machine: &str) -> PluginOptions {
        PluginOptions {
            machine: machine.to_owned(),
            dir: format!("/home/remys/.local/share/autosched/work-reports/{machine}"),
            credentials: "/home/remys/.config/autosched/work-report-upload.json".to_owned(),
        }
    }

    fn upsert(config: &str, machine: &str) -> String {
        upsert_plugin(config, &options(machine)).unwrap().0
    }

    #[test]
    fn an_empty_object_gets_a_plugins_array() {
        for config in ["{}", "{}\n", "{\n}\n", "  { }  "] {
            let updated = upsert(config, "zbook");
            let value: Value = serde_json::from_str(&updated).unwrap();
            assert_eq!(value["plugins"][0]["package"], PLUGIN_PACKAGE);
            assert_eq!(value["plugins"][0]["options"]["machine"], "zbook");
        }
    }

    #[test]
    fn the_users_own_settings_stay_byte_for_byte() {
        // Everything but the new key: the model, an MCP server with a token,
        // the user's own plugins, a deliberately unusual layout.
        let config = r#"{
  "$schema": "https://opencode.ai/config.json",
  "model": "digitalocean/deepseek-v4-flash-0731",
  "mcp": {
    "sentry": {
      "type": "local",
      "environment": { "TOKEN": "sntryu_secret" }
    }
  },
  "plugins": [
    "/home/remys/dev/agent-w"
  ]
}
"#;
        let updated = upsert(config, "zbook");
        // Every line the user wrote is still there, in order.
        for line in config.lines().filter(|line| !line.contains("plugins")) {
            assert!(updated.contains(line), "{line:?} is gone from\n{updated}");
        }
        let value: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(
            value["mcp"]["sentry"]["environment"]["TOKEN"],
            "sntryu_secret"
        );
        assert_eq!(value["plugins"].as_array().unwrap().len(), 2);
        assert_eq!(value["plugins"][0], "/home/remys/dev/agent-w");
        assert_eq!(value["plugins"][1]["package"], PLUGIN_PACKAGE);
    }

    #[test]
    fn a_second_install_updates_the_entry_in_place() {
        let once = upsert("{\n  \"model\": \"a\"\n}\n", "zbook");
        let twice = upsert(&once, "laptop");
        let value: Value = serde_json::from_str(&twice).unwrap();
        let plugins = value["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 1, "one entry, not two");
        assert_eq!(plugins[0]["options"]["machine"], "laptop");
        assert!(
            twice.contains("\"model\": \"a\""),
            "the rest of the file is untouched"
        );

        // Installing the same options again writes nothing.
        let (_, changed) = upsert_plugin(&twice, &options("laptop")).unwrap();
        assert!(!changed);
    }

    #[test]
    fn a_string_entry_of_ours_is_replaced_by_the_object_entry() {
        let config = r#"{"plugins":["github:Xowap/autosched#main::path:plugins/work-report"]}"#;
        let updated = upsert(config, "zbook");
        let value: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(value["plugins"].as_array().unwrap().len(), 1);
        assert_eq!(value["plugins"][0]["options"]["machine"], "zbook");
    }

    #[test]
    fn an_empty_plugins_array_is_filled() {
        for config in ["{\"plugins\": []}", "{\n  \"plugins\": [\n  ]\n}\n"] {
            let updated = upsert(config, "zbook");
            let value: Value = serde_json::from_str(&updated).unwrap();
            assert_eq!(value["plugins"].as_array().unwrap().len(), 1);
            assert_eq!(value["plugins"][0]["package"], PLUGIN_PACKAGE);
        }
    }

    #[test]
    fn a_comment_or_a_trailing_comma_is_refused_with_the_entry_to_paste() {
        for config in [
            "{\n  // the model\n  \"model\": \"a\"\n}",
            "{\n  \"model\": \"a\",\n}",
        ] {
            let error = upsert_plugin(config, &options("zbook")).unwrap_err();
            let message = error.to_string();
            assert!(
                message.contains("add this plugin entry by hand"),
                "{message}"
            );
            assert!(message.contains(PLUGIN_PACKAGE), "{message}");
        }
    }

    #[test]
    fn plugins_that_is_not_an_array_is_refused() {
        let error = upsert_plugin("{\"plugins\": \"*\"}", &options("zbook")).unwrap_err();
        assert!(error.to_string().contains("not an array"), "{error}");
    }

    #[test]
    fn a_config_that_is_not_an_object_is_refused() {
        let error = upsert_plugin("[]", &options("zbook")).unwrap_err();
        assert!(error.to_string().contains("not a JSON object"), "{error}");
    }

    #[test]
    fn a_plugins_key_nested_in_another_object_is_not_the_one() {
        let config = r#"{
  "mcp": { "sentry": { "plugins": ["not ours"] } }
}
"#;
        let updated = upsert(config, "zbook");
        let value: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(value["mcp"]["sentry"]["plugins"][0], "not ours");
        assert_eq!(value["plugins"][0]["package"], PLUGIN_PACKAGE);
    }

    #[test]
    fn only_our_package_is_read_back() {
        assert_eq!(configured_plugin("{}").unwrap(), None);
        assert_eq!(
            configured_plugin(
                r#"{"plugins":["github:someone/else",{"package":"github:Xowap/autosched#main::path:plugins/work-report"}]}"#
            )
            .unwrap()
            .as_deref(),
            Some(PLUGIN_PACKAGE)
        );
        assert_eq!(
            configured_plugin(
                r#"{"plugins":["github:Xowap/autosched#main::path:plugins/work-report"]}"#
            )
            .unwrap()
            .as_deref(),
            Some(PLUGIN_PACKAGE)
        );
        let error = configured_plugin("{ /* comments */ }").unwrap_err();
        assert!(error.to_string().contains("not plain JSON"), "{error}");

        let error = configured_plugin(r#"{"plugins": "*"}"#).unwrap_err();
        assert!(error.to_string().contains("not an array"), "{error}");
    }

    #[test]
    fn the_output_is_always_valid_json() {
        let configs = [
            "{}",
            "{\"a\":1}",
            "{\"plugins\":[]}",
            "{\"plugins\":[\"x\"]}",
            "{\n  \"a\": [1, 2],\n  \"b\": {\"c\": true}\n}\n",
        ];
        for config in configs {
            let updated = upsert(config, "zbook");
            let value: Value = serde_json::from_str(&updated)
                .unwrap_or_else(|error| panic!("{config:?} became invalid: {error}\n{updated}"));
            assert!(value["plugins"].as_array().is_some());
        }
    }
}
