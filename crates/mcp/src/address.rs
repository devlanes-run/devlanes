//! Keeps the addresses of peer-to-peer connections out of tool results,
//! which go to the model's provider. `devlanes remote ls` and `devlanes
//! daemon clients` show them to the user; a result keeps the connection's
//! kind, scope and latency.

use serde_json::Value;

use crate::child::Output;

/// What stands in the text where an address was.
const HIDDEN: &str = "[address hidden]";

/// Hides every connection address in `output`: `path.address` in its JSON
/// and the `address` beside such a path when it is the path's IP, both set
/// to null, and the same addresses wherever its text shows them, except a
/// loopback one.
pub(crate) fn hide(output: &mut Output) {
    let mut found = hide_in_data(&mut output.data);
    // An address with its port goes before its IP alone, which it contains.
    found.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    found.dedup();
    for text in [&mut output.stdout, &mut output.stderr] {
        for address in &found {
            *text = hide_in_text(text, address);
        }
    }
}

/// Sets every `path.address` in `data` to null, and the `address` next to
/// that `path` when it holds the path's IP, and returns what the text must
/// lose too: every removed address but a loopback one.
pub(crate) fn hide_in_data(data: &mut Value) -> Vec<String> {
    let mut found = Vec::new();
    hide_below(data, &mut found);
    found
}

/// [`hide_in_data`] for `value` and everything in it.
fn hide_below(value: &mut Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            let address = map
                .get_mut("path")
                .and_then(|path| path.get_mut("address"))
                .map(Value::take);
            if let Some(Value::String(address)) = address {
                let parsed = address.parse::<std::net::SocketAddr>().ok();
                let ip = parsed.map_or_else(|| address.clone(), |socket| socket.ip().to_string());
                if map.get("address").and_then(Value::as_str) == Some(ip.as_str()) {
                    map.insert("address".into(), Value::Null);
                }
                // A loopback address tells nobody anything, and the text
                // also shows it for the ports a mirror binds, which must stay.
                // Decided from the address itself, not from `scope`, so a
                // wrong scope never lets another address through.
                let loopback =
                    parsed.is_some_and(|socket| socket.ip().to_canonical().is_loopback());
                if !loopback {
                    found.extend([address, ip]);
                }
            }
            for value in map.values_mut() {
                hide_below(value, found);
            }
        }
        Value::Array(items) => {
            for item in items {
                hide_below(item, found);
            }
        }
        _ => {}
    }
}

/// `text` with each occurrence of `address` replaced that has no letter or
/// digit right before or after it, so `10.0.0.1` inside `10.0.0.12` stays.
/// An IPv6 address followed by `:` and more groups, as `2001:db8::1` in
/// `2001:db8::1:5`, is replaced too, which hides more than needed.
fn hide_in_text(text: &str, address: &str) -> String {
    let mut hidden = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, _) in text.match_indices(address) {
        let end = at + address.len();
        let before = text[..at].chars().next_back();
        let after = text[end..].chars().next();
        if before.is_some_and(|c| c.is_ascii_alphanumeric())
            || after.is_some_and(|c| c.is_ascii_alphanumeric())
        {
            continue;
        }
        hidden.push_str(&text[copied..at]);
        hidden.push_str(HIDDEN);
        copied = end;
    }
    hidden.push_str(&text[copied..]);
    hidden
}
