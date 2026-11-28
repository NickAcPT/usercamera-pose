# usercamera-pose

App that connects to VRChat via OSCQuery to expose the User's Camera pose via REST and Websockets (made in Rust)

## Capture timing

The default build waits 45 ms after moving the camera before capturing the next
fresh Spout frame. Override the delay with Clap's `--capture-delay` option:

```sh
cargo run --release -- --capture-delay 60
```

To wait for a shot transition instead of a fixed delay:

```sh
cargo run --release --features cut-detection
```

With `cut-detection`, `--capture-delay` is compiled out and rejected by the CLI.
The camera pose is sent immediately, without waiting for a baseline frame.
The capture worker retains the previous `VRCSender1` frame's samples between
requests. Its first received frame starts the initial shot and is returned;
subsequent captures compare fresh frames and wait for a detected cut. The first
frame cannot confirm that the requested pose has rendered. A five-second timeout
returns HTTP 503; there is no unchanged-frame fallback for subsequent captures.

Detection samples a 32×32 RGB grid, ignoring alpha and row padding. A cut requires
an average absolute channel change of at least 3/255 across the grid, with at
least 10% of the samples changing by an average of 8/255 or more. Resolution
changes establish a new baseline. This is a visual heuristic, not pose
confirmation: identical or subtly different views and gradual transitions can
time out; flashes or motion can be classified as cuts.

Set `RUST_LOG=usercamera_pose=debug` to log capture requests, Spout dimensions and
format, nonzero frame-difference scores, cut decisions, and returned PNG sizes.

## Live OSC parameters

The service advertises `/avatar` (besides `/usercamera`) in its OSCQuery tree, so VRChat sends it
every avatar parameter change, avatar change (`/avatar/change`) and camera message as it happens.
They are streamed on a WebSocket:

```
ws://localhost:3000/osc/ws                              # everything
ws://localhost:3000/osc/ws?prefix=/avatar/parameters    # only avatar parameters
```

The first text message is a snapshot of VRChat's current `/avatar` values (from OSCQuery; empty
`values` when VRChat is not reachable), then one message per received OSC message:

```json
{"type":"snapshot","t":1764331381123,"values":{"/avatar/parameters/Hat":true,"/avatar/change":"avtr_..."}}
{"type":"message","t":1764331381456,"address":"/avatar/parameters/Hat","value":false}
```

`t` is the receive time in Unix milliseconds. Messages with several arguments carry an array.
When a client falls more than 8192 messages behind, it gets `{"type":"lagged","skipped":n}`.
