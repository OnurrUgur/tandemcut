//! The server on raw JSON-RPC lines (#68): a line that is not valid JSON gets a parse error, and
//! the next request is still answered.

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
