//! OpenAI Codex CLI surface — adoption discovery + rollout-tail
//! telemetry.

pub mod discovery;
pub mod telemetry;

/// Whether a process whose executable the process table reports as `name` (a file name or a
/// path) is Codex: `codex`, `codex.exe`, or a binary its npm package vendors per target.
pub fn is_codex_process(name: &str) -> bool {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    file.to_ascii_lowercase().starts_with("codex")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_is_known_by_its_executable_however_it_was_installed() {
        for name in [
            "codex",
            "codex.exe",
            "CODEX.EXE",
            "codex-x86_64-pc-windows-msvc.exe",
            "/opt/homebrew/lib/node_modules/@openai/codex/vendor/aarch64-apple-darwin/codex/codex",
            r"C:\Users\me\AppData\Roaming\npm\node_modules\@openai\codex\vendor\codex.exe",
        ] {
            assert!(is_codex_process(name), "{name}");
        }
    }

    #[test]
    fn its_shims_and_other_programs_are_not_codex() {
        for name in ["node.exe", "node", "claude.exe", "pwsh.exe", "/Users/me/codex-work/bin/zsh", ""]
        {
            assert!(!is_codex_process(name), "{name}");
        }
    }
}
