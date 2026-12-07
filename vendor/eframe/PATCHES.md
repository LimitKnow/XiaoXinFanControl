# eframe 0.31.1

The source, data, and manifests are from the [eframe 0.31.1 crates.io package](https://crates.io/crates/eframe/0.31.1). The package records [upstream commit `1669e52`](https://github.com/emilk/egui/tree/1669e52a7ccfc3489c1b0999b9ed48894a0b3887).

This copy retains the upstream [MIT](LICENSE-MIT) and [Apache 2.0](LICENSE-APACHE) licenses.

`src/native/run.rs` backports the redraw scheduling fix from [egui #8398](https://github.com/emilk/egui/pull/8398). After sending any due redraw requests, the event loop waits until the next scheduled redraw or until an event arrives. This avoids consuming a CPU core while a hidden window delivers no redraw event.

On Windows, the same file also handles the repaint requested by a hidden window's close event immediately. This lets the tray menu close the app while its window stays hidden and preserves the app's ability to cancel the close.

On Windows, the Glow backend reports root-window minimize and restore events to the app even when the window cannot repaint. The `native-icon-resource` feature lets this app load the executable's multi-size icon resource directly. Native clipboard support is enabled and browser link handling is omitted.
