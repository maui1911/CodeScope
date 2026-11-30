use std::time::{Duration, Instant};

use codescope_terminal::{Backend, ColorPalette, SpawnConfig, TerminalSize};

const TASK: &str = "echo $((600+79))";
const WHAT_THE_TASK_PRINTS: &str = "679";
const SUBMIT_AFTER_TYPING: Duration = Duration::from_millis(200);

fn screen(backend: &Backend) -> Vec<String> {
    let snapshot = backend.snapshot(&ColorPalette::default());
    snapshot
        .lines
        .iter()
        .map(|runs| runs.iter().map(|run| run.text.as_str()).collect::<String>())
        .map(|line| line.trim().to_owned())
        .collect()
}

fn shows(backend: &Backend, wanted: impl Fn(&str) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if screen(backend).iter().any(|line| wanted(line)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn a_terminal_that_is_never_drawn_runs_on_and_takes_the_next_task() {
    let backend = Backend::spawn(SpawnConfig {
        size: TerminalSize { num_lines: 30, num_cols: 100, cell_width: 8, cell_height: 18 },
        ..SpawnConfig::default()
    })
    .expect("spawn a shell");
    assert!(shows(&backend, |line| !line.is_empty()), "the shell printed nothing");

    backend.write_input(TASK.as_bytes().to_vec());
    std::thread::sleep(SUBMIT_AFTER_TYPING);
    backend.write_input(&b"\r"[..]);

    let ran = shows(&backend, |line| line.starts_with(WHAT_THE_TASK_PRINTS));
    assert!(ran, "the task didn't run: {:#?}", screen(&backend));
}
