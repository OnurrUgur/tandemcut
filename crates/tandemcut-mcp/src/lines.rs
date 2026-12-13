//! The line layer between the client and `rmcp` (#68). `rmcp` drops a line that is not valid
//! JSON without a word, so a client that sent one waits until it times out, and it answers
//! valid JSON that is not a request with no `id` at all, which a strict client may drop (#77).
//! Here every complete line is parsed first. One that does not parse gets a JSON-RPC parse
//! error (`-32700`) that names the problem; valid JSON that is not a request or a response gets
//! an Invalid Request error (`-32600`); every other line goes on to `rmcp` unchanged. On the
//! way out, an error reply from `rmcp` that has no `id` gets `"id": null`, so every error the
//! client sees carries one, whatever shape `rmcp` rejected (#77).

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::Sender;

/// Longest line read whole, the same as `rmcp`'s own limit. A longer line goes on to `rmcp`
/// unread, which answers it as an invalid request (`-32600`).
const MAX_LINE: u64 = 16 * 1024 * 1024;

const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// Copies `input` to `server` line by line, and sends an error to `replies` for each line that
/// is not valid JSON or not a JSON-RPC message, instead of passing it on. Ends at the end of
/// `input`.
pub(crate) async fn screen(
    input: impl AsyncRead + Unpin,
    mut server: impl AsyncWrite + Unpin,
    replies: Sender<Vec<u8>>,
) -> std::io::Result<()> {
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut input)
            .take(MAX_LINE)
            .read_until(b'\n', &mut line)
            .await?;
        if read == 0 {
            return Ok(());
        }
        if !line.ends_with(b"\n") && read as u64 == MAX_LINE {
            // Too long to read whole: pass it on as it comes, for `rmcp` to answer.
            server.write_all(&line).await?;
            loop {
                line.clear();
                let read = (&mut input)
                    .take(MAX_LINE)
                    .read_until(b'\n', &mut line)
                    .await?;
                server.write_all(&line).await?;
                if read == 0 || line.ends_with(b"\n") {
                    break;
                }
            }
            server.flush().await?;
            continue;
        }
        match refusal(&line) {
            Some(reply) => {
                // Waits while the queue is full, so a flood of bad lines can't grow memory.
                if replies.send(reply).await.is_err() {
                    return Ok(());
                }
            }
            None => {
                server.write_all(&line).await?;
                server.flush().await?;
            }
        }
    }
}

/// Copies `server`'s output to `replies` one whole line at a time, so a parse error can never
/// land inside one of its lines, and gives each error reply without an `id` a null one.
pub(crate) async fn lines_of(
    server: impl AsyncRead + Unpin,
    replies: Sender<Vec<u8>>,
) -> std::io::Result<()> {
    let mut server = BufReader::new(server);
    loop {
        let mut line = Vec::new();
        if server.read_until(b'\n', &mut line).await? == 0 {
            return Ok(());
        }
        if replies.send(with_id(line)).await.is_err() {
            return Ok(());
        }
    }
}

/// `line` with `"id": null` added when it is an error reply with no `id` key, and unchanged
/// otherwise. JSON-RPC requires the key on every response; `rmcp` leaves it out when it can't
/// read the request's id, and a strict client may then drop the reply (#77). Patching every
/// such reply here covers each shape `rmcp` rejects, rather than this layer guessing them.
/// Only lines that mention `"error"` are parsed, so large tool results go through untouched.
pub(crate) fn with_id(line: Vec<u8>) -> Vec<u8> {
    if !line.windows(7).any(|w| w == b"\"error\"") {
        return line;
    }
    let needs_id = matches!(
        serde_json::from_slice::<Value>(&line),
        Ok(Value::Object(ref reply)) if reply.contains_key("error") && !reply.contains_key("id")
    );
    let open = line.iter().position(|b| *b == b'{');
    let Some(open) = open.filter(|_| needs_id) else {
        return line;
    };
    let mut patched = Vec::with_capacity(line.len() + 10);
    patched.extend_from_slice(&line[..=open]);
    patched.extend_from_slice(b"\"id\":null");
    let rest = &line[open + 1..];
    if !rest
        .iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|b| *b == b'}')
    {
        patched.push(b',');
    }
    patched.extend_from_slice(rest);
    patched
}

/// The error this layer answers `line` with, a line with its newline, or None when the line
/// goes on to `rmcp`: a request, a notification or a response (or an empty line). A line that
/// is not valid JSON gets a parse error (`-32700`); valid JSON that is none of those gets an
/// Invalid Request error (`-32600`) with the message's `id`, or null when it has none (#77).
/// Like `rmcp`, a byte-order mark and a carriage return are ignored.
pub(crate) fn refusal(line: &[u8]) -> Option<Vec<u8>> {
    let text = line.strip_suffix(b"\n").unwrap_or(line);
    let text = text.strip_suffix(b"\r").unwrap_or(text);
    let text = text.strip_prefix(UTF8_BOM).unwrap_or(text);
    if text.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let (id, code, message) = match serde_json::from_slice::<Value>(text) {
        Err(error) => (
            top_level_id(text),
            -32700,
            format!("the request is not valid JSON: {error}"),
        ),
        Ok(message) => {
            let problem = not_a_message(&message)?;
            let id = match message.get("id") {
                Some(id @ (Value::Number(_) | Value::String(_))) => id.clone(),
                _ => Value::Null,
            };
            (id, -32600, format!("not a JSON-RPC request: {problem}"))
        }
    };
    let reply = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    });
    let mut reply = serde_json::to_vec(&reply).ok()?;
    reply.push(b'\n');
    Some(reply)
}

/// Why `message` is not a JSON-RPC message, or None when it is one: an object with a `method`
/// (a request or a notification) or with a `result` or an `error` (the client's answer to a
/// request from the server). Anything else gets no answer from `rmcp` that a client can match.
fn not_a_message(message: &Value) -> Option<&'static str> {
    match message {
        Value::Object(object)
            if ["method", "result", "error"]
                .iter()
                .any(|key| object.contains_key(*key)) =>
        {
            None
        }
        Value::Object(_) => Some("it has no \"method\""),
        Value::Array(_) => Some("batches are not supported (MCP dropped them in 2025-06-18)"),
        _ => Some("it is not a JSON object"),
    }
}

/// The request's `id` when it can still be read from a line that does not parse: a number or a
/// string given as the top-level object's `id`, and null otherwise. JSON-RPC asks for null on
/// every parse error; giving the id back when it can be read departs from that on purpose
/// (#68), so the client can tell which request failed and stop waiting for it. Only the top
/// level counts, so an `id` in the tool's arguments is never taken for it.
fn top_level_id(text: &[u8]) -> Value {
    let mut depth = 0usize;
    let mut i = 0;
    while i < text.len() {
        match text[i] {
            b'"' => {
                let Some(end) = string_end(text, i) else {
                    return Value::Null;
                };
                if depth == 1
                    && &text[i..=end] == b"\"id\""
                    && let Some(id) = value_after_colon(text, end + 1)
                {
                    return id;
                }
                i = end;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    Value::Null
}

/// The index of the quote that closes the string opening at `start`.
fn string_end(text: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < text.len() {
        match text[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// The number or string after the colon that follows a key ending before `from`, if it parses.
fn value_after_colon(text: &[u8], from: usize) -> Option<Value> {
    let skip = |mut i: usize| {
        while text.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        i
    };
    let mut i = skip(from);
    if text.get(i) != Some(&b':') {
        return None;
    }
    i = skip(i + 1);
    let end = if text.get(i) == Some(&b'"') {
        string_end(text, i)? + 1
    } else {
        i + text[i..]
            .iter()
            .position(|b| matches!(b, b',' | b'}' | b']') || b.is_ascii_whitespace())
            .unwrap_or(text.len() - i)
    };
    serde_json::from_slice::<Value>(&text[i..end])
        .ok()
        .filter(|id| id.is_number() || id.is_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(line: &str) -> Value {
        let reply = refusal(format!("{line}\n").as_bytes()).expect("an error");
        serde_json::from_slice(&reply).unwrap()
    }

    #[test]
    fn messages_and_empty_lines_pass() {
        assert!(refusal(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n").is_none());
        assert!(refusal(b"\xEF\xBB\xBF{\"method\":\"notifications/initialized\"}\r\n").is_none());
        assert!(refusal(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{}}\n").is_none());
        assert!(refusal(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"error\":{}}\n").is_none());
        assert!(refusal(b"\n").is_none());
        assert!(refusal(b"  \r\n").is_none());
    }

    #[test]
    fn valid_json_that_is_not_a_message_is_an_invalid_request() {
        for (line, id) in [
            ("42", Value::Null),
            ("null", Value::Null),
            ("{}", Value::Null),
            ("[]", Value::Null),
            (r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#, Value::Null),
            (r#"{"jsonrpc":"2.0","id":7}"#, json!(7)),
            (r#"{"id":"x","params":{}}"#, json!("x")),
            (r#"{"id":{"a":1}}"#, Value::Null),
        ] {
            let r = reply(line);
            assert_eq!(r["error"]["code"], json!(-32600), "{line}");
            assert_eq!(r["id"], id, "{line}");
            assert!(r.as_object().unwrap().contains_key("id"), "{line}");
        }
        let message = reply("[]")["error"]["message"].as_str().unwrap().to_owned();
        assert!(message.contains("batches"), "{message}");
    }

    #[test]
    fn a_number_out_of_range_names_the_problem_and_keeps_the_id() {
        let r = reply(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"trim_clip","arguments":{"id":"c_take","out":1e400}}}"#,
        );
        assert_eq!(r["id"], json!(2));
        assert_eq!(r["error"]["code"], json!(-32700));
        let message = r["error"]["message"].as_str().unwrap();
        assert!(
            message.starts_with("the request is not valid JSON: number out of range"),
            "{message}"
        );
    }

    #[test]
    fn only_the_top_level_id_counts() {
        let r = reply(
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"arguments":{"id":"c_take","out":Infinity}},"id":"call-4"}"#,
        );
        assert_eq!(r["id"], json!("call-4"));
        let r = reply(r#"{"params":{"id":7,"out":Infinity}}"#);
        assert_eq!(r["id"], Value::Null);
        let r = reply(r#"{"a":"\"id\":9","id":3,"x":NaN}"#);
        assert_eq!(r["id"], json!(3));
    }

    #[test]
    fn an_error_reply_without_an_id_gets_a_null_one() {
        let patched = with_id(b"{\"jsonrpc\":\"2.0\",\"error\":{\"code\":-32600}}\n".to_vec());
        assert!(patched.ends_with(b"\n"));
        let r: Value = serde_json::from_slice(&patched).unwrap();
        assert_eq!(r.get("id"), Some(&Value::Null));
        assert_eq!(r["error"]["code"], json!(-32600));
        for line in [
            &b"{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{}}\n"[..],
            b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{}}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{\"text\":\"\\\"error\\\"\"}}\n",
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{}}\n",
            b"{\"jsonrpc\":\"2.0\",\"result\":{\"error\":1}}\n",
        ] {
            assert_eq!(
                with_id(line.to_vec()),
                line,
                "{}",
                String::from_utf8_lossy(line)
            );
        }
    }

    #[test]
    fn a_line_that_is_not_json_at_all_gets_a_null_id() {
        let r = reply("hello");
        assert_eq!(r["id"], Value::Null);
        assert!(
            r["error"]["message"]
                .as_str()
                .unwrap()
                .contains("expected value")
        );
        assert_eq!(reply(r#"{"id":1e400,"x":1}"#)["id"], Value::Null);
    }
}
