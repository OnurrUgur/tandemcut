//! The server on raw JSON-RPC lines (#68, #77): a line that is not valid JSON gets a parse error,
//! valid JSON that is not a request gets an Invalid Request error with an `id`, and the next
//! request is still answered.

use serde_json::{Value, json};
use tandemcut_mcp::{Options, serve};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// How long the test waits for any one reply.
const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

#[tokio::test]
async fn a_line_that_is_not_valid_json_gets_a_parse_error_and_the_next_request_an_answer() {
    let dir = std::env::temp_dir().join(format!("tandemcut-mcp-lines-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut client_out, server_in) = tokio::io::duplex(1 << 16);
    let (server_out, client_in) = tokio::io::duplex(1 << 16);
    let server = tokio::spawn(serve(
        Options {
            dir: dir.clone(),
            project: None,
            actor: None,
            program: None,
            allow_media: Vec::new(),
        },
        server_in,
        server_out,
    ));
    let mut replies = BufReader::new(client_in).lines();
    // A server that never answers must fail the test, not hang it.
    let mut next = async || -> Value {
        let line = tokio::time::timeout(WAIT, replies.next_line())
            .await
            .expect("no reply within 5 seconds")
            .unwrap()
            .expect("a reply");
        serde_json::from_str(&line).unwrap()
    };

    let lines = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"raw","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    ];
    for line in lines {
        client_out
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }
    assert_eq!(next().await["id"], json!(1));

    // The line from the issue: a number too large for a double.
    client_out
        .write_all(
            concat!(
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"trim_clip","#,
                r#""arguments":{"id":"c_take","out":1e400}}}"#,
                "\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let error = next().await;
    assert_eq!(error["id"], json!(2));
    assert_eq!(error["error"]["code"], json!(-32700));
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("number out of range"), "{message}");

    // `Infinity`, with the id after the arguments.
    client_out
        .write_all(
            concat!(
                r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"trim_clip","#,
                r#""arguments":{"id":"c_take","out":Infinity}},"id":3}"#,
                "\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    assert_eq!(next().await["id"], json!(3));

    client_out
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/list\"}\n")
        .await
        .unwrap();
    let listed = next().await;
    assert_eq!(listed["id"], json!(4));
    assert!(
        listed["result"]["tools"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
    );

    drop(client_out);
    tokio::time::timeout(WAIT, server)
        .await
        .expect("the server did not stop within 5 seconds after its input closed")
        .unwrap()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn valid_json_that_is_not_a_request_gets_one_invalid_request_reply_with_an_id() {
    let dir = std::env::temp_dir().join(format!("tandemcut-mcp-lines-77-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut client_out, server_in) = tokio::io::duplex(1 << 16);
    let (server_out, client_in) = tokio::io::duplex(1 << 16);
    let server = tokio::spawn(serve(
        Options {
            dir: dir.clone(),
            project: None,
            actor: None,
            program: None,
            allow_media: Vec::new(),
        },
        server_in,
        server_out,
    ));
    let mut replies = BufReader::new(client_in).lines();
    // A server that never answers must fail the test, not hang it.
    let mut next = async || -> Value {
        let line = tokio::time::timeout(WAIT, replies.next_line())
            .await
            .expect("no reply within 5 seconds")
            .unwrap()
            .expect("a reply");
        serde_json::from_str(&line).unwrap()
    };

    let lines = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"raw","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    ];
    for line in lines {
        client_out
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }
    assert_eq!(next().await["id"], json!(1));

    // The lines from the issue, each answered once, in order, with `id` present.
    for (line, id) in [
        ("42", Value::Null),
        ("null", Value::Null),
        ("{}", Value::Null),
        ("[]", Value::Null),
        (r#"[{"jsonrpc":"2.0","id":2,"method":"ping"}]"#, Value::Null),
        (r#"{"jsonrpc":"2.0","id":7}"#, json!(7)),
    ] {
        client_out
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let reply = next().await;
        assert_eq!(reply["error"]["code"], json!(-32600), "{line}: {reply}");
        assert_eq!(reply.get("id"), Some(&id), "{line}: {reply}");
    }

    // Objects that look like messages but are malformed go on to `rmcp`, which rejects them;
    // its reply gets `"id": null` on the way out when it has none.
    for line in [
        r#"{"jsonrpc":"2.0","id":9,"method":5}"#,
        r#"{"jsonrpc":"2.0","id":9,"method":null}"#,
        r#"{"id":9,"method":"ping"}"#,
        r#"{"jsonrpc":"1.0","id":9,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":2.5,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":9,"method":"ping","params":"x"}"#,
        r#"{"jsonrpc":"2.0","result":{}}"#,
        r#"{"jsonrpc":"2.0","id":9,"method":"ping","result":{}}"#,
    ] {
        client_out
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let reply = next().await;
        assert!(reply.get("error").is_some(), "{line}: {reply}");
        assert!(reply.get("id").is_some(), "{line}: {reply}");
    }

    // The next request is still answered, and it is the next line out: nothing else came back
    // for the lines above.
    client_out
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"ping\"}\n")
        .await
        .unwrap();
    let pong = next().await;
    assert_eq!(pong["id"], json!(8), "{pong}");
    assert!(pong.get("result").is_some(), "{pong}");

    drop(client_out);
    tokio::time::timeout(WAIT, server)
        .await
        .expect("the server did not stop within 5 seconds after its input closed")
        .unwrap()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
