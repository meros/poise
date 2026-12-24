//! JSON spelled as sway spells it. Some programs compare an answer as text: Waybar turns its sway
//! modules off unless `subscribe` answers exactly `{"success": true}`.

/// `json` as sway writes it with json-c: `{ "a": [ 1, 2 ], "b": [ ] }`, and `\/` in strings.
#[must_use]
pub fn sway_text(json: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(json.len() + json.len() / 4);
    let (mut in_string, mut escaped, mut opened) = (false, false, false);
    for &byte in json {
        if in_string {
            if byte == b'/' && !escaped {
                out.push(b'\\');
            }
            out.push(byte);
            in_string = byte != b'"' || escaped;
            escaped = byte == b'\\' && !escaped;
            continue;
        }
        match byte {
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            b'{' | b'[' => out.extend([byte, b' ']),
            b'}' | b']' if opened => out.push(byte),
            b'}' | b']' => out.extend([b' ', byte]),
            b',' | b':' => out.extend([byte, b' ']),
            _ => {
                in_string = byte == b'"';
                out.push(byte);
            }
        }
        opened = matches!(byte, b'{' | b'[');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(json: &str) -> String {
        String::from_utf8(sway_text(json.as_bytes())).expect("utf-8")
    }

    #[test]
    fn json_is_spaced_as_in_sway() {
        // The right side is what sway 1.12 sent.
        assert_eq!(text(r#"[{"success":true}]"#), r#"[ { "success": true } ]"#);
        assert_eq!(text("[]"), "[ ]");
        assert_eq!(
            text(r#"{"first":false,"payload":"a/b"}"#),
            r#"{ "first": false, "payload": "a\/b" }"#
        );
    }

    #[test]
    fn strings_keep_what_they_say() {
        let value = serde_json::json!({
            "a": "x, y: [z] {\"q\"} \\", "b/c": "\\/\n\t å", "n": [1.0, -2, null, {}, [[]]],
        });
        let once = sway_text(value.to_string().as_bytes());
        let back: serde_json::Value = serde_json::from_slice(&once).expect("still JSON");
        assert_eq!(back, value);
        assert_eq!(sway_text(&once), once, "text that is spaced already stays");
    }
}
