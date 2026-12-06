//! End-to-end MCP protocol test: build a small wall with JSON-RPC tool calls only (issue #37).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_core::{ColorId, Mat3A, Vec3};
use quickbrick_ldraw::open_model_bytes;
use quickbrick_mcp::{ModelSession, QuickBrickMcpServer};
use rmcp::ServiceExt;
use serde_json::{Value, json};
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn send_rpc(writer: &mut (impl AsyncWriteExt + Unpin), msg: &Value) {
    let line = format!("{}\n", serde_json::to_string(msg).unwrap());
    writer.write_all(line.as_bytes()).await.unwrap();
    writer.flush().await.unwrap();
}

async fn recv_rpc(reader: &mut (impl AsyncBufReadExt + Unpin)) -> Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).await.unwrap();
    assert!(n > 0, "unexpected EOF from MCP server");
    serde_json::from_str(&line).unwrap()
}

async fn call_tool(
    writer: &mut (impl AsyncWriteExt + Unpin),
    reader: &mut (impl AsyncBufReadExt + Unpin),
    id: u64,
    name: &str,
    arguments: Value,
) -> Value {
    send_rpc(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": arguments
            }
        }),
    )
    .await;
    let resp = recv_rpc(reader).await;
    assert_eq!(resp["id"], id, "mismatched response id: {resp}");
    assert!(
        resp.get("error").is_none(),
        "tool {name} returned JSON-RPC error: {resp}"
    );
    let is_error = resp["result"].get("isError").and_then(Value::as_bool).unwrap_or(false);
    assert!(!is_error, "tool {name} returned tool error: {resp}");
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn builds_small_snapped_wall_via_mcp_tool_calls_only() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = QuickBrickMcpServer::new(ModelSession::new(None));

    let server_task = tokio::spawn(async move {
        let running = server.serve(server_io).await.unwrap();
        let _ = running.waiting().await;
    });

    let (client_read, mut client_write) = tokio::io::split(client_io);
    let mut reader = BufReader::new(client_read);

    // 1. Standard MCP initialize handshake.
    send_rpc(
        &mut client_write,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "e2e-test", "version": "0.0.1" }
            }
        }),
    )
    .await;
    let init_resp = recv_rpc(&mut reader).await;
    assert_eq!(init_resp["id"], 1);
    assert!(init_resp["result"]["serverInfo"]["name"] == "quickbrick");

    send_rpc(
        &mut client_write,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    )
    .await;

    // 2. Create a new model.
    let desc = call_tool(&mut client_write, &mut reader, 2, "model_new", json!({})).await;
    assert_eq!(desc["placement_count"], 0);

    // 3. Place row 0: two 2x4 red bricks side-by-side at x = -40 and x = +40.
    let b1 = call_tool(
        &mut client_write,
        &mut reader,
        3,
        "part_add",
        json!({ "part": "3001.dat", "color": 4, "position": [-40.0, 0.0, 0.0] }),
    )
    .await;
    assert_eq!(b1["placement"]["id"], 1);

    let b2 = call_tool(
        &mut client_write,
        &mut reader,
        4,
        "part_add",
        json!({ "part": "3001.dat", "color": 4, "position": [40.0, 0.0, 0.0] }),
    )
    .await;
    assert_eq!(b2["placement"]["id"], 2);

    // 4. Place row 1: bridging 2x4 yellow brick near (3, -21, -2) -> snaps to (0, -24, 0) across both base bricks (8 studs!).
    let b3 = call_tool(
        &mut client_write,
        &mut reader,
        5,
        "part_add",
        json!({ "part": "3001.dat", "color": 14, "position": [3.0, -21.0, -2.0], "snap": true }),
    )
    .await;
    assert_eq!(b3["placement"]["id"], 3);
    assert_eq!(b3["matched_pairs"], 8);
    assert_eq!(b3["placement"]["position"], json!([0.0, -24.0, 0.0]));

    // 5. Recolour brick 3 to Blue (1).
    let recoloured = call_tool(
        &mut client_write,
        &mut reader,
        6,
        "part_recolour",
        json!({ "id": 3, "color": 1 }),
    )
    .await;
    assert_eq!(recoloured["color"], 1);

    // 6. Add an extra brick 4 on top, then undo it.
    let _b4 = call_tool(
        &mut client_write,
        &mut reader,
        7,
        "part_add",
        json!({ "part": "3001.dat", "color": 2, "position": [0.0, -48.0, 0.0], "snap": true }),
    )
    .await;
    let undone = call_tool(&mut client_write, &mut reader, 8, "model_undo", json!({})).await;
    assert_eq!(undone["undone"], true);

    // 7. Describe and save the wall to a temporary `.mpd`.
    let final_desc = call_tool(&mut client_write, &mut reader, 9, "model_describe", json!({})).await;
    assert_eq!(final_desc["placement_count"], 3);

    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let out_path = std::env::temp_dir().join(format!("quickbrick_e2e_wall_{nanos}.mpd"));
    let _saved = call_tool(
        &mut client_write,
        &mut reader,
        10,
        "model_save",
        json!({ "path": out_path.to_string_lossy() }),
    )
    .await;

    // Close client stream so server task exits cleanly.
    drop(client_write);
    drop(reader);
    let _ = server_task.await;

    // 8. Independently parse the saved `.mpd` and verify exact wall geometry.
    let bytes = fs::read(&out_path).unwrap();
    let model = open_model_bytes(&bytes, Some("wall.mpd")).unwrap();
    let expected = [
        (ColorId(4), Vec3::new(-40.0, 0.0, 0.0)),
        (ColorId(4), Vec3::new(40.0, 0.0, 0.0)),
        (ColorId(1), Vec3::new(0.0, -24.0, 0.0)),
    ];
    assert_eq!(model.len(), expected.len());
    for (i, (placement, (color, position))) in model.placements().iter().zip(expected).enumerate() {
        assert_eq!(placement.part.as_str(), "3001.dat", "brick {i}");
        assert_eq!(placement.color, color, "brick {i}");
        assert_eq!(Vec3::from(placement.transform.translation), position, "brick {i}");
        assert!(
            placement.transform.matrix3.abs_diff_eq(Mat3A::IDENTITY, 1e-6),
            "brick {i} should be unrotated"
        );
    }

    // 9. Reopen the saved wall in a fresh session: no two bricks may collide.
    let mut check = ModelSession::new(None);
    check.open_model(&out_path).unwrap();
    assert_eq!(check.model().len(), 3);
    assert_eq!(
        check.colliding_pairs(),
        Vec::<(u64, u64)>::new(),
        "saved wall has colliding bricks"
    );

    let _ = fs::remove_file(&out_path);
}
