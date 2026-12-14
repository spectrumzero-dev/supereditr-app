mod apple;
#[cfg(unix)]
mod claude_prompt;
mod http;

/// Writes a shell script a test then runs, executable by its owner. A child process writes it: a
/// file this process has open for writing is also open, for a moment, in a child another test's
/// thread starts just then, and Linux refuses to run a file that is open for writing ("Text file
/// busy").
#[cfg(unix)]
fn write_script(path: &std::path::Path, body: &str) {
    use std::io::Write;
    let mut shell = std::process::Command::new("/bin/sh")
        .args(["-c", r#"cat > "$0" && chmod 700 "$0""#])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    shell.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
    assert!(shell.wait().unwrap().success(), "writing {}", path.display());
}
