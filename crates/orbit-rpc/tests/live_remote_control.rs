//! Compatibility test against the companion service and a real Pi runtime.

use orbit_rpc::{CommandBody, Event, PiClient};
use std::{env, path::Path, time::Duration};

#[test]
fn real_pi_through_managed_bridge() {
    let Ok(workspace) = env::var("ORBIT_REMOTE_SMOKE_WORKSPACE") else {
        eprintln!("skipping: ORBIT_REMOTE_SMOKE_WORKSPACE is unset");
        return;
    };
    let workspace = Path::new(&workspace);
    let pi = env::var("PI_BIN").expect("CI provides the real Pi entry point");
    let client = PiClient::spawn_with_bin(&pi, workspace, Some(&workspace.join("sessions")))
        .expect("start the managed Orbit Pi client");
    let result = client.send_blocking(CommandBody::GetState, Duration::from_secs(20));
    match result {
        Ok(Event::Response { command, success: true, data: Some(data), .. }) => {
            assert_eq!(command, "get_state");
            assert!(data["sessionId"].is_string(), "Pi did not return a session ID");
        }
        response => panic!("Orbit did not receive a Pi state reply: {response:?}"),
    }
    client.stop_process();
}
