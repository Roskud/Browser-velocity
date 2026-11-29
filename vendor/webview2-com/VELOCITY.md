# webview2-com 0.39.1, as Velocity builds it

This is a copy of the `webview2-com` crate, version 0.39.1, from crates.io
(<https://github.com/wravery/webview2-rs>, MIT license, see `LICENSE`). The
browser's `Cargo.toml` puts it in place of the published crate with
`[patch.crates-io]`, so wry uses it too.

The first commit that added this folder holds the crate exactly as published.
The one change is in `src/lib.rs`, `wait_with_pump`, the loop wry runs on the
window thread while it waits for WebView2 to create a view, to take a script
to run in every page, or to list cookies:

- The published loop waits in `GetMessageA` with no time limit. `WM_TIMER`
  is the last message Windows hands out: it is made only when nothing else is
  waiting, and while a visible window keeps asking to be painted (which tao
  does while it buffers events, that is, during this very wait) a plain
  `GetMessage` loop never gets one. Delayed work that WebView2 runs off timers
  then waits as long as the painting goes on, and the window does not answer.
- The changed loop does what the browser's own `pump_until`
  (`src/webview/win.rs`) does: it takes timer messages first on every round,
  dispatches other messages in bounded batches, and gives up after
  `WAIT_LIMIT`, returning an error instead of waiting for ever. A `WM_QUIT`
  it meets is posted again for the main loop instead of being swallowed. It
  dispatches with the `W` functions, as the windows of tao are Unicode ones.

To move to a newer webview2-com, take the published crate, make the same
change, and keep this note.
