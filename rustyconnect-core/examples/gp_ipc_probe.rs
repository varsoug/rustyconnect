//! Manual probe: exercise the GPConnect service IPC handshake.
//! `snapshot` prints the Attached VpnEnv JSON (look at
//! tunnel_state/vpn_state); `disconnect` sends a Disconnect request.
//! Run: `cargo run -p rustyconnect-core --example gp_ipc_probe [snapshot|disconnect]`

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mode = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "disconnect".into());
    match mode.as_str() {
        "snapshot" => match rustyconnect_core::gpconnect::attach_snapshot().await {
            Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap()),
            Err(e) => println!("snapshot failed: {e}"),
        },
        _ => match rustyconnect_core::gpconnect::request_disconnect().await {
            Ok(()) => println!("disconnect accepted"),
            Err(e) => println!("disconnect failed: {e}"),
        },
    }
}
