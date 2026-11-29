# Orbit Remote Control

Orbit Remote connects a native iOS or Android app to Pi processes managed by the `orbit-remote` background service. Each desktop session uses its existing Pi runtime, model configuration, extensions, and access mode. The companion can follow desktop-originated messages and streaming replies, send a prompt, queue a follow-up, steer or stop a turn, and answer a pending permission request with **Allow once** or **Deny**.

## Build artifacts

Download `orbit-remote-service`, `OrbitRemote-iOS-unsigned`, and `OrbitRemote-Android-debug` from the **Orbit Remote Control** Actions run for your commit. Use a desktop build from the same branch. The daemon comes in macOS, Linux, and Windows variants. The iOS archive is unsigned and requires signing before installing it on a device. iOS 26 and later use SwiftUI Liquid Glass controls. iOS 17–25 use the system bordered controls. Android 8 and later can install the debug APK.

## Run the service

Run the service on the computer that hosts Orbit, under the same user account. Use your platform’s user service manager to keep it running across logins. The service can run independently of the Orbit window. Use `orbit-remote token` twice to generate two distinct credentials.

| Variable | Set on | Purpose |
|---|---|---|
| `ORBIT_REMOTE_BRIDGE_TOKEN` | Service and desktop | Authenticates the local desktop bridge |
| `ORBIT_REMOTE_TOKEN` | Service | Authenticates the mobile API. Enter the same value in the companion app |
| `ORBIT_REMOTE_CONTROL_BIN` | Desktop | Absolute path to the extracted `orbit-remote` executable |
| `ORBIT_REMOTE_BRIDGE_ADDR` | Service and desktop | Optional loopback bridge address. Defaults to `127.0.0.1:47621` |
| `ORBIT_REMOTE_HTTP_ADDR` | Service | Optional API address. Defaults to `127.0.0.1:47620` |
| `ORBIT_REMOTE_TLS_CERT`, `ORBIT_REMOTE_TLS_KEY` | Service | Certificate and private key paths when the daemon terminates HTTPS |

Start `orbit-remote serve`, then launch Orbit with the two desktop variables in its environment. For a Finder or Start menu launch, configure the environment of the app launcher. Open or start a session after launching Orbit with the bridge enabled. Active sessions from the earlier Orbit process become available after reopening them through the bridge.

The companion requires an HTTPS URL with a certificate trusted by the device. Point an HTTPS reverse proxy or private VPN HTTPS endpoint at the loopback API, or configure the daemon's TLS variables and binding address directly. Store service credentials in a user-only configuration file or secret store. A mobile token grants control over the managed sessions for that computer, so use a private network and rotate the token when removing a device.

## Session behavior

The service retains live Pi processes when the desktop bridge disconnects. A fresh Orbit instance can reattach to a retained local session by reopening its transcript in the same workspace. The app follows the service's bounded recent event history, with cursors for reconnection. Pi keeps its normal on-disk session store. Restarting the service ends its live processes and clears the remote event buffer.

Mobile approvals apply to a single live Orbit Guard request. The first decision wins, and Pi applies its existing policy checks. The companion shows text output and tool names. Desktop-only extension dialogs and permanent permission rules remain available in Orbit. The mobile app uses foreground polling, including reconnect after returning to the app.

## Verify the connection

1. Open two Orbit sessions. Send a prompt from the desktop and confirm that the companion lists both sessions and displays the prompt and streamed reply in the correct session.
2. Send a reply from the companion, then queue and steer a new turn. Confirm the same session updates in Orbit.
3. In Ask mode, trigger a permission request. Choose **Deny** on the companion and verify that Orbit dismisses the card. Repeat with **Allow once**. Verify that switching sessions does not let an old card answer a new request.
4. Exit Orbit while a turn runs, observe its progress on the companion, then reopen the same local transcript. Stop the turn and confirm both surfaces settle.
