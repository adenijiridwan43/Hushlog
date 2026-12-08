//! TUI mode at the process boundary: what the viewer refuses, and what it
//! never writes when it cannot draw. **Owner: WP6.**
//!
//! The interactive part is covered by unit tests in `src/tui/` (the model, the
//! renderer against ratatui's `TestBackend`, and the loader against the real
//! pipeline). A test process has no terminal, so what is left to prove here is
//! the refusal path: a viewer that cannot draw must say so and must not emit
//! escape bytes into a pipe.

mod common;

#[test]
fn the_viewer_refuses_a_pipe_it_cannot_draw_on() {
    let mut cmd = common::hushlog();
    cmd.arg("--tui")
        .arg(common::fixture("synthetic-npm-build.log"));
    let out = cmd.output().expect("hushlog runs");
    assert!(!out.status.success(), "there is no terminal to draw on");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--tui"), "{stderr}");
    assert!(stderr.contains("terminal"), "{stderr}");
    // Not one escape byte reached the pipe.
    assert!(
        out.stdout.is_empty(),
        "stdout must stay clean: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn the_viewer_refuses_a_render_format() {
    let mut cmd = common::hushlog();
    cmd.args(["--tui", "--format", "json"])
        .arg(common::fixture("synthetic-npm-build.log"));
    let out = cmd.output().expect("hushlog runs");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--format"), "{stderr}");
}
