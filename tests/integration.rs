// Black-box integration tests for diffview.
//
// Pure-function tests live in src/main.rs (`#[cfg(test)] mod tests`); this file
// only tests observable subprocess behavior.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

mod common;
use common::{Repo, State, Stubs, command, parse_list_rows, run, run_with, strip_ansi};

// --- helpers ---

fn header_state(state: &mut State, repo: &Repo, target: &str, mode: &str, ws: &str, sbs: &str, exclude: &str) {
    state.file("DIFFVIEW_TARGET_FILE", target);
    state.file("DIFFVIEW_MODE_FILE", mode);
    state.file("DIFFVIEW_WS_FILE", ws);
    state.file("DIFFVIEW_SBS_FILE", sbs);
    state.file("DIFFVIEW_EXCLUDE_FILE", exclude);
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    let head = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
    state.setenv("DIFFVIEW_MERGE_BASE_TARGET", &head);
    state.setenv("DIFFVIEW_TARGET", target);
}

fn header_state_default(state: &mut State, repo: &Repo) {
    header_state(state, repo, "HEAD", "files", "", "false", "false");
}

fn list_env(state: &mut State, repo: &Repo, target: &str, exclude: &str, ws: &str) {
    state.file("DIFFVIEW_TARGET_FILE", target);
    state.file("DIFFVIEW_EXCLUDE_FILE", exclude);
    state.file("DIFFVIEW_WS_FILE", ws);
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    state.setenv("DIFFVIEW_TARGET", target);
}

#[test]
fn cli_help_prints_usage() {
    let repo = Repo::new();
    let state = State::new();
    let stubs = Stubs::new();
    stubs.add("fzf", "exit 99");

    for args in [["--help"].as_slice(), &["w", "--help"]] {
        let r = run(&repo, &state, &stubs, args);
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
        assert!(
            r.stdout.lines().any(|line| line.starts_with("Usage: diffview ")),
            "{args:?}: {}",
            r.stdout
        );
    }
}

// --- cmd_context ---

#[test]
fn cmd_context_clamps_high() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    let p = state.file("DIFFVIEW_CONTEXT_FILE", "5");
    let r = run(&repo, &state, &stubs, &["context", "+1000"]);
    assert_eq!(r.code, 0);
    assert_eq!(fs::read_to_string(&p).unwrap(), "999");
}

#[test]
fn cmd_context_clamps_low() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    let p = state.file("DIFFVIEW_CONTEXT_FILE", "5");
    run(&repo, &state, &stubs, &["context", "-100"]);
    assert_eq!(fs::read_to_string(&p).unwrap(), "0");
}

// --- cmd_resize ---

#[test]
fn cmd_resize_writes_size() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    let p = state.file("DIFFVIEW_SIZE_FILE", "80");
    let r = run(&repo, &state, &stubs, &["resize", "+3", "diffview> "]);
    assert_eq!(fs::read_to_string(&p).unwrap(), "83");
    assert!(r.stdout.contains("change-preview-window(right,83%,wrap)"));
}

#[test]
fn cmd_resize_in_filter_prompt_navigates() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_SIZE_FILE", "80");
    let r = run(&repo, &state, &stubs, &["resize", "+3", "filter> "]);
    assert_eq!(r.stdout.trim(), "backward-word");
}

// --- cmd_nav ---

fn nav(dir: &str, prompt: &str) -> String {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let state = State::new();
    run(&repo, &state, &stubs, &["nav", dir, prompt]).stdout.trim().to_string()
}

#[test]
fn cmd_nav_in_text_prompts_moves_cursor() {
    for prompt in ["send> ", "filter> "] {
        assert_eq!(nav("left", prompt), "backward-char", "{prompt}");
        assert_eq!(nav("right", prompt), "forward-char", "{prompt}");
    }
}

#[test]
fn cmd_nav_in_list_prompts_ignores_horizontal_arrows() {
    for prompt in ["diffview> ", "target> "] {
        assert_eq!(nav("left", prompt), "", "{prompt}");
        assert_eq!(nav("right", prompt), "", "{prompt}");
    }
}

#[test]
fn cmd_nav_moves_selection_vertically_except_in_send() {
    for prompt in ["diffview> ", "target> ", "filter> "] {
        assert_eq!(nav("up", prompt), "up", "{prompt}");
        assert_eq!(nav("down", prompt), "down", "{prompt}");
    }
    assert_eq!(nav("up", "send> "), "");
    assert_eq!(nav("down", "send> "), "");
}

// --- send ---

const UNREACHABLE: &str = "change-header(send: caller pane\nunreachable from here)";

fn send_args(query: &str) -> [&str; 4] {
    ["enter-action", "send> ", query, "selected.py"]
}

fn stub_tmux(stubs: &Stubs, body: &str) {
    let log = stubs.logdir.join("tmux.log");
    stubs.add("tmux", &format!("printf '%s\\t' \"$@\" >> {0:?}\nprintf '\\n' >> {0:?}\n{body}", log));
}

#[test]
fn send_text_failure() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.setenv("POPUP_CALLER_PANE", "%42");
    stub_tmux(&stubs, "exit 1");

    let r = run(&repo, &state, &stubs, &send_args("explain this"));
    assert!(r.stdout.starts_with(UNREACHABLE), "{}", r.stdout);
    assert_eq!(stubs.calls("tmux"), [vec!["send-keys", "-t", "%42", "-l", "--", "explain this"]]);
}

#[test]
fn send_delivers_queries_to_the_pane_verbatim() {
    let cases = [
        ("", "- why this", "- why this"),
        ("", "--help", "--help"),
        ("src/foo.py", "--help", "In src/foo.py: --help"),
        ("", "fix foo();", "fix foo();"),
        ("", ";", ";"),
        ("", "a;;", "a;;"),
        ("", r"a\;", r"a\;"),
        ("src/foo.py", "fix foo();", "In src/foo.py: fix foo();"),
    ];
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    let socket = state.dir.join("tmux.sock");
    let received = state.dir.join("received");
    fs::write(&received, "").unwrap();
    let pane = Command::new("tmux")
        .env_remove("TMUX")
        .args(["-f", "/dev/null", "-S"])
        .arg(&socket)
        .args(["new-session", "-d", "-P", "-F", "#{pane_id}", "bash", "-c"])
        .arg(r#"for ((i = 0; i < $2; i++)); do
    IFS= read -r -t 10 line || exit 1
    printf '%s\n' "$line"
done > "$1""#)
        .arg("bash")
        .arg(&received)
        .arg(cases.len().to_string())
        .output()
        .unwrap();
    assert!(pane.status.success(), "{}", String::from_utf8_lossy(&pane.stderr));
    let pane = std::str::from_utf8(&pane.stdout).unwrap().trim();
    let socket = socket.to_str().unwrap();
    state.setenv("POPUP_CALLER_SOCKET_PANE", pane);
    state.setenv("POPUP_CALLER_SOCKET", socket);
    state.setenv("POPUP_CALLER_PANE", "%42");
    stub_tmux(&stubs, r#"[[ -z "${TMUX+x}" && $1 == -S ]] || exit 99
PATH=${PATH#*:} exec tmux "$@""#);

    for (file, query, _) in cases {
        state.file("DIFFVIEW_SEND_FILE", file);
        let r = run_with(&repo, &state, &stubs, &send_args(query), &[("TMUX", "/tmp/other,123,0")]);
        assert!(!r.stdout.contains(UNREACHABLE), "{query}: {}", r.stdout);
    }
    let calls = stubs.calls("tmux");
    assert_eq!(calls.len(), 2 * cases.len());
    for pair in calls.chunks_exact(2) {
        assert_eq!(pair[0][..7], ["-S", socket, "send-keys", "-t", pane, "-l", "--"]);
        assert_eq!(pair[1], ["-S", socket, "send-keys", "-t", pane, "Enter"]);
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    let submitted = loop {
        let submitted = fs::read_to_string(&received).unwrap();
        if submitted.matches('\n').count() >= cases.len() || Instant::now() >= deadline {
            break submitted;
        }
        sleep(Duration::from_millis(10));
    };
    let expected = cases.map(|(_, _, line)| line).join("\n") + "\n";
    assert_eq!(submitted, expected);
}

#[test]
fn send_socket_failure_never_uses_another_caller() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.setenv("POPUP_CALLER_SOCKET", "/tmp/popup");
    state.setenv("POPUP_CALLER_PANE", "%42");
    stub_tmux(&stubs, r#"if [[ "$1" == show-environment ]]; then echo "DIFFVIEW_CALLER=%43"; fi
[[ "$*" != *" Enter" ]]"#);

    let r = run(&repo, &state, &stubs, &send_args("explain this"));
    assert!(r.stdout.starts_with(UNREACHABLE), "an absent socket pane must fail");
    assert!(stubs.calls("tmux").is_empty());

    state.setenv("POPUP_CALLER_SOCKET_PANE", "%44");
    let r = run(&repo, &state, &stubs, &send_args("explain this"));
    assert!(r.stdout.starts_with(UNREACHABLE), "{}", r.stdout);
    assert_eq!(stubs.calls("tmux"), [
        vec!["-S", "/tmp/popup", "send-keys", "-t", "%44", "-l", "--", "explain this"],
        vec!["-S", "/tmp/popup", "send-keys", "-t", "%44", "Enter"],
    ]);
}

#[test]
fn send_with_query_calls_tmux() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_SEND_FILE", "src/foo.py");
    stubs.record(
        "tmux",
        r#"case "$1" in
    show-environment) echo "DIFFVIEW_CALLER=%42" ;;
esac"#,
    );
    let r = run(&repo, &state, &stubs, &send_args("explain this"));
    assert!(!r.stdout.contains(UNREACHABLE), "{}", r.stdout);
    let calls = stubs.calls("tmux");
    assert_eq!(
        calls[1],
        vec!["send-keys", "-t", "%42", "-l", "--", "In src/foo.py: explain this"]
    );
    assert_eq!(calls[2], vec!["send-keys", "-t", "%42", "Enter"]);
}

#[test]
fn send_uses_the_caller_captured_by_the_popup() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.setenv("POPUP_CALLER_PANE", "%42");
    stubs.record("tmux", r#"
if [[ "$1" == show-environment ]]; then echo "DIFFVIEW_CALLER=%43"; fi
"#);
    let r = run(&repo, &state, &stubs, &send_args("explain this"));
    assert!(!r.stdout.contains(UNREACHABLE), "{}", r.stdout);
    assert_eq!(stubs.calls("tmux"), [
        vec!["send-keys", "-t", "%42", "-l", "--", "explain this"],
        vec!["send-keys", "-t", "%42", "Enter"],
    ]);
}

#[test]
fn send_strips_tmux_from_env() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_SEND_FILE", "");
    stubs.add(
        "tmux",
        r#"if [[ -n "$TMUX" ]]; then
    echo "TMUX leaked: $TMUX" >&2
    exit 99
fi
case "$1" in
    show-environment) echo "DIFFVIEW_CALLER=%1" ;;
esac
exit 0"#,
    );
    let r = run_with(
        &repo, &state, &stubs, &send_args("hi"),
        &[("TMUX", "/tmp/popup,123,0")],
    );
    assert!(!r.stdout.contains(UNREACHABLE), "TMUX leaked");
}

// --- cmd_open ---

/// Write a diffview config selecting `template` as the editor, under a temp
/// XDG_CONFIG_HOME the run will read, and stub `editor_name` so its argv is logged.
fn config_editor(state: &mut State, stubs: &Stubs, editor_name: &str, template: &str) {
    let cfg_dir = state.dir.join("diffview");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config"), format!("# diffview config\neditor = {}\n", template)).unwrap();
    let xdg = state.dir.to_string_lossy().into_owned();
    state.setenv("XDG_CONFIG_HOME", &xdg);
    stubs.record(editor_name, "");
}

/// Repo whose working tree changes foo.py around line 42 (a single hunk there).
fn repo_with_hunk_at_42() -> Repo {
    let repo = Repo::new();
    let big: String = (1..60).map(|i| format!("line {}\n", i)).collect();
    repo.write("foo.py", &big);
    repo.commit_all("init foo");
    let mut lines: Vec<&str> = big.lines().collect();
    lines[41] = "MODIFIED";
    let modified: String = lines.iter().map(|l| format!("{}\n", l)).collect();
    repo.write("foo.py", &modified);
    repo
}

#[test]
fn cmd_open_config_editor_gets_file_and_hunk_line() {
    let repo = repo_with_hunk_at_42();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.file("DIFFVIEW_TARGET_FILE", "HEAD");
    state.file("DIFFVIEW_WS_FILE", "");
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    config_editor(&mut state, &stubs, "myed", "myed $file +$line");

    let r = run(&repo, &state, &stubs, &["open", "foo.py"]);
    assert_eq!(r.code, 0);
    let calls = stubs.calls("myed");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0][0], "foo.py");
    assert!(calls[0][1].starts_with('+'));
    let line: i32 = calls[0][1][1..].parse().unwrap();
    assert!(line >= 30 && line <= 45, "expected hunk line ~42, got {}", line);
}

#[test]
fn cmd_open_substitutes_line_before_file_and_defaults_to_one() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("foo.py", "seed\n");
    repo.commit_all("init foo");
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.file("DIFFVIEW_TARGET_FILE", "HEAD");
    state.file("DIFFVIEW_WS_FILE", "");
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    // nvim-style ordering: line flag before the file; no hunk → line 1.
    config_editor(&mut state, &stubs, "myed", "myed +$line $file");

    let r = run(&repo, &state, &stubs, &["open", "foo.py"]);
    assert_eq!(r.code, 0);
    let calls = stubs.calls("myed");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0][0], "+1");
    assert_eq!(calls[0][1], "foo.py");
}

#[test]
fn cmd_open_noop_in_target_mode() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "target");
    config_editor(&mut state, &stubs, "myed", "myed $file +$line");
    let r = run(&repo, &state, &stubs, &["open", "foo.py"]);
    assert_eq!(r.code, 0);
    assert!(stubs.calls("myed").is_empty());
}

#[test]
fn cmd_open_falls_back_to_env_editor_without_config() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("foo.py", "seed\n");
    repo.commit_all("init foo");
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.file("DIFFVIEW_TARGET_FILE", "HEAD");
    state.file("DIFFVIEW_WS_FILE", "");
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    // No config file: point XDG at the config-less temp dir and rely on the
    // ${VISUAL:-${EDITOR:-vi}} +$line $file default. Neutralize any inherited VISUAL.
    let xdg = state.dir.to_string_lossy().into_owned();
    state.setenv("XDG_CONFIG_HOME", &xdg);
    state.setenv("VISUAL", "");
    state.setenv("EDITOR", "myed");
    stubs.record("myed", "");

    let r = run(&repo, &state, &stubs, &["open", "foo.py"]);
    assert_eq!(r.code, 0);
    let calls = stubs.calls("myed");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0][0], "+1");
    assert_eq!(calls[0][1], "foo.py");
}

// --- cmd_view ---

/// Write a diffview config selecting `template` as the system opener, and stub
/// `opener_name` so its argv is logged.
fn config_opener(state: &mut State, stubs: &Stubs, opener_name: &str, template: &str) {
    let cfg_dir = state.dir.join("diffview");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config"), format!("# diffview config\nopener = {}\n", template)).unwrap();
    let xdg = state.dir.to_string_lossy().into_owned();
    state.setenv("XDG_CONFIG_HOME", &xdg);
    stubs.record(opener_name, "");
}

/// The opener is spawned detached, so its argv log lands after diffview exits.
fn wait_for_calls(stubs: &Stubs, name: &str) -> Vec<Vec<String>> {
    for _ in 0..300 {
        let calls = stubs.calls(name);
        if !calls.is_empty() {
            return calls;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{} was never called", name);
}

fn view_state(state: &mut State, repo: &Repo, target: &str) {
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.file("DIFFVIEW_TARGET_FILE", target);
    state.file("DIFFVIEW_WS_FILE", "");
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
}

#[test]
fn cmd_view_opens_the_checkout_for_a_plain_target() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("img.png", "committed\n");
    repo.commit_all("add img");
    repo.write("img.png", "worktree\n");
    view_state(&mut state, &repo, "HEAD");
    config_opener(&mut state, &stubs, "myopen", "myopen $file");

    let r = run(&repo, &state, &stubs, &["view", "img.png"]);
    assert_eq!(r.code, 0, "stderr: {}", r.stderr);
    let calls = wait_for_calls(&stubs, "myopen");
    assert_eq!(calls.len(), 1);
    assert!(calls[0][0].ends_with("img.png"), "got {}", calls[0][0]);
    assert_eq!(fs::read_to_string(&calls[0][0]).unwrap(), "worktree\n");
}

#[test]
fn cmd_view_extracts_the_range_tip_not_the_checkout() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("img.png", "v1\n");
    let a = repo.commit_all("v1");
    repo.write("img.png", "v2\n");
    let b = repo.commit_all("v2");
    repo.write("img.png", "worktree\n");
    view_state(&mut state, &repo, &format!("{}..{}", a, b));
    config_opener(&mut state, &stubs, "myopen", "myopen $file");

    let r = run(&repo, &state, &stubs, &["view", "img.png"]);
    assert_eq!(r.code, 0, "stderr: {}", r.stderr);
    let calls = wait_for_calls(&stubs, "myopen");
    assert_eq!(fs::read_to_string(&calls[0][0]).unwrap(), "v2\n");
}

#[test]
fn cmd_view_smudges_an_extracted_blob() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    // Stand-in for Git LFS: a checkout filter that rewrites the stored pointer.
    repo.git(&["config", "filter.fake.clean", "cat"]);
    repo.git(&["config", "filter.fake.smudge", "sed s/POINTER/REALBYTES/"]);
    repo.write(".gitattributes", "*.png filter=fake -text\n");
    repo.write("img.png", "POINTER-1\n");
    let a = repo.commit_all("v1");
    repo.write("img.png", "POINTER-2\n");
    let b = repo.commit_all("v2");
    view_state(&mut state, &repo, &format!("{}..{}", a, b));
    config_opener(&mut state, &stubs, "myopen", "myopen $file");

    let r = run(&repo, &state, &stubs, &["view", "img.png"]);
    assert_eq!(r.code, 0, "stderr: {}", r.stderr);
    let calls = wait_for_calls(&stubs, "myopen");
    assert_eq!(fs::read_to_string(&calls[0][0]).unwrap(), "REALBYTES-2\n");
}

#[test]
fn cmd_view_falls_back_to_the_old_side_when_the_file_is_gone() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("img.png", "committed\n");
    repo.commit_all("add img");
    fs::remove_file(repo.path.join("img.png")).unwrap();
    view_state(&mut state, &repo, "HEAD");
    config_opener(&mut state, &stubs, "myopen", "myopen $file");

    let r = run(&repo, &state, &stubs, &["view", "img.png"]);
    assert_eq!(r.code, 0, "stderr: {}", r.stderr);
    let calls = wait_for_calls(&stubs, "myopen");
    assert_eq!(fs::read_to_string(&calls[0][0]).unwrap(), "committed\n");
}

#[test]
fn cmd_view_reuses_one_temp_path_per_blob() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("img.png", "v1\n");
    let a = repo.commit_all("v1");
    repo.write("img.png", "v2\n");
    let b = repo.commit_all("v2");
    view_state(&mut state, &repo, &format!("{}..{}", a, b));
    config_opener(&mut state, &stubs, "myopen", "myopen $file");

    run(&repo, &state, &stubs, &["view", "img.png"]);
    wait_for_calls(&stubs, "myopen");
    run(&repo, &state, &stubs, &["view", "img.png"]);
    for _ in 0..300 {
        if stubs.calls("myopen").len() >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let calls = stubs.calls("myopen");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0][0], calls[1][0]);
}

#[test]
fn cmd_view_noop_in_target_mode() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "target");
    config_opener(&mut state, &stubs, "myopen", "myopen $file");
    let r = run(&repo, &state, &stubs, &["view", "img.png"]);
    assert_eq!(r.code, 0);
    assert!(stubs.calls("myopen").is_empty());
}

// --- cmd_toggle (viewed marking) ---

#[test]
fn cmd_toggle_marks_file_viewed() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("foo.py", "hello\n");
    let viewed = repo.path.join(".git/diff-viewed");
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    state.setenv("DIFFVIEW_VIEWED", viewed.to_string_lossy().as_ref());
    let h = repo.hash_object("foo.py");

    run(&repo, &state, &stubs, &["toggle", "foo.py"]);
    assert_eq!(fs::read_to_string(&viewed).unwrap(), format!("{} foo.py\n", h));
}

#[test]
fn cmd_toggle_unmarks_when_already_viewed_at_same_hash() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("foo.py", "hello\n");
    let h = repo.hash_object("foo.py");
    let viewed = repo.path.join(".git/diff-viewed");
    fs::write(&viewed, format!("{} foo.py\nother bar.py\n", h)).unwrap();
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    state.setenv("DIFFVIEW_VIEWED", viewed.to_string_lossy().as_ref());

    run(&repo, &state, &stubs, &["toggle", "foo.py"]);
    let text = fs::read_to_string(&viewed).unwrap();
    assert!(!text.contains("foo.py"), "got: {:?}", text);
    assert!(text.contains("bar.py"));
}

#[test]
fn cmd_toggle_noop_in_target_mode() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "target");
    let r = run(&repo, &state, &stubs, &["toggle", "foo.py"]);
    assert_eq!(r.code, 0);
}

// --- cmd_toggle_ws / sbs / exclude ---

#[test]
fn cmd_toggle_ws_flips() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    header_state_default(&mut state, &repo);
    let p = state.file("DIFFVIEW_WS_FILE", "");

    let r = run(&repo, &state, &stubs, &["toggle-ws"]);
    assert_eq!(r.code, 0);
    assert_eq!(fs::read_to_string(&p).unwrap(), "-w");
    assert!(r.stdout.contains("reload-sync"));
    assert!(r.stdout.contains("change-header"));

    run(&repo, &state, &stubs, &["toggle-ws"]);
    assert_eq!(fs::read_to_string(&p).unwrap(), "");
}

#[test]
fn cmd_toggle_sbs_flips() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    header_state_default(&mut state, &repo);
    let p = state.file("DIFFVIEW_SBS_FILE", "false");

    run(&repo, &state, &stubs, &["toggle-sbs"]);
    assert_eq!(fs::read_to_string(&p).unwrap(), "true");
    run(&repo, &state, &stubs, &["toggle-sbs"]);
    assert_eq!(fs::read_to_string(&p).unwrap(), "false");
}

#[test]
fn cmd_toggle_exclude_flips() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    header_state_default(&mut state, &repo);
    let p = state.file("DIFFVIEW_EXCLUDE_FILE", "false");

    run(&repo, &state, &stubs, &["toggle-exclude"]);
    assert_eq!(fs::read_to_string(&p).unwrap(), "true");
    run(&repo, &state, &stubs, &["toggle-exclude"]);
    assert_eq!(fs::read_to_string(&p).unwrap(), "false");
}

#[test]
fn cmd_toggle_exclude_tests_flips_and_updates_header() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    stubs.add("fzf", "exit 0");
    let mut state = State::new();
    header_state(&mut state, &repo, "HEAD", "files", "-w", "true", "true");
    let path = state.file("DIFFVIEW_EXCLUDE_TESTS_FILE", "false");

    for (enabled, header) in [("true", "s w x c · u"), ("false", "s w x · u")] {
        let r = run(&repo, &state, &stubs, &["toggle-exclude-tests"]);
        assert_eq!(r.code, 0, "{}", r.stderr);
        assert_eq!(fs::read_to_string(&path).unwrap(), enabled);
        assert!(r.stdout.starts_with("reload-sync("), "{}", r.stdout);
        assert!(
            r.stdout.trim_end().ends_with(&format!(" list)+change-header({header})")),
            "{}",
            r.stdout
        );
    }
}

// --- cmd_toggle_target ---

#[test]
fn cmd_toggle_target_switches_to_target_mode() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    header_state_default(&mut state, &repo);
    let mode = state.file("DIFFVIEW_MODE_FILE", "files");
    let filt = state.file("DIFFVIEW_FILTER_FILE", "");
    let target_filter = state.file("DIFFVIEW_TARGET_FILTER_FILE", "old-target-filter");

    let r = run(&repo, &state, &stubs, &["toggle-target", "--help"]);
    assert_eq!(fs::read_to_string(&mode).unwrap(), "target");
    assert_eq!(fs::read_to_string(&filt).unwrap(), "--help");
    assert_eq!(fs::read_to_string(&target_filter).unwrap(), "");
    assert!(r.stdout.contains("change-prompt(target> )"));
    assert!(r.stdout.contains("disable-search"));
    assert!(r.stdout.contains("clear-query"));
}

#[test]
fn cmd_toggle_target_noop_in_target_mode() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "target");
    let r = run(&repo, &state, &stubs, &["toggle-target", "q"]);
    assert_eq!(r.code, 0);
    assert_eq!(r.stdout, "");
}

// --- cmd_enter_action ---

#[test]
fn cmd_enter_action_target_mode_picks_target() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    header_state(&mut state, &repo, "HEAD", "target", "", "false", "false");
    let target_file = state.file("DIFFVIEW_TARGET_FILE", "");
    state.file("DIFFVIEW_MODE_FILE", "target");
    state.file("DIFFVIEW_FILTER_FILE", "previous-filter");

    let r = run(
        &repo, &state, &stubs,
        &["enter-action", "target> ", "q", "abc123^..abc123"],
    );
    assert_eq!(fs::read_to_string(&target_file).unwrap(), "abc123^..abc123");
    assert!(r.stdout.contains("change-prompt(diffview> )"));
    assert!(r.stdout.contains("disable-search+transform-query("));
    assert!(!r.stdout.contains("rebind(load,"));
}

#[test]
fn cmd_enter_action_target_mode_load_more() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "target");
    let limit = state.file("DIFFVIEW_RECENT_LIMIT_FILE", "10");
    let r = run(
        &repo, &state, &stubs,
        &["enter-action", "target> ", "", "__LOAD_MORE__"],
    );
    assert_eq!(fs::read_to_string(&limit).unwrap(), "20");
    assert!(r.stdout.contains("reload-sync"));
}

#[test]
fn cmd_enter_action_send_prompt_with_query_triggers_send() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.file("DIFFVIEW_FILTER_FILE", "saved");
    state.file("DIFFVIEW_SEND_FILE", "original.py");
    state.setenv("POPUP_CALLER_PANE", "%42");
    stubs.record("tmux", "");

    let r = run(
        &repo, &state, &stubs,
        &["enter-action", "send> ", "--help", "src/foo.py"],
    );
    assert_eq!(stubs.calls("tmux"), [
        vec!["send-keys", "-t", "%42", "-l", "--", "In original.py: --help"],
        vec!["send-keys", "-t", "%42", "Enter"],
    ]);
    assert!(r.stdout.starts_with("change-header("));
    assert!(!r.stdout.contains("unreachable from here"));
    assert!(r.stdout.contains("transform-query(cat \"$DIFFVIEW_FILTER_FILE\")"));
}

#[test]
fn cmd_enter_action_shows_send_failure_in_header() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    header_state_default(&mut state, &repo);
    state.setenv("POPUP_CALLER_SOCKET", "/tmp/popup");
    state.setenv("POPUP_CALLER_SOCKET_PANE", "%44");
    state.setenv("POPUP_CALLER_PANE", "%42");
    stub_tmux(&stubs, "exit 1");

    let r = run(&repo, &state, &stubs, &["enter-action", "send> ", "hi", "src/foo.py"]);
    assert_eq!(r.code, 0);
    assert!(r.stdout.contains(UNREACHABLE));
    assert_eq!(stubs.calls("tmux"), [
        vec!["-S", "/tmp/popup", "send-keys", "-t", "%44", "-l", "--", "hi"],
    ]);
}

#[test]
fn cmd_enter_action_send_prompt_without_query_just_restores() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.setenv("POPUP_CALLER_PANE", "%42");
    stubs.record("tmux", "");
    state.file("DIFFVIEW_FILTER_FILE", "saved");

    let r = run(
        &repo, &state, &stubs,
        &["enter-action", "send> ", "", "src/foo.py"],
    );
    assert!(stubs.calls("tmux").is_empty());
    assert!(!r.stdout.contains("change-header("));
    assert!(r.stdout.contains("change-prompt(diffview> )"));
    assert!(r.stdout.contains("transform-query(cat \"$DIFFVIEW_FILTER_FILE\")"));
}

#[test]
fn cmd_enter_action_default_enters_send_prompt() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "files");
    let filt = state.file("DIFFVIEW_FILTER_FILE", "");
    let send = state.file("DIFFVIEW_SEND_FILE", "");

    let r = run(
        &repo, &state, &stubs,
        &["enter-action", "diffview> ", "--help", "src/foo.py"],
    );
    assert_eq!(fs::read_to_string(&filt).unwrap(), "--help");
    assert_eq!(fs::read_to_string(&send).unwrap(), "src/foo.py");
    assert!(r.stdout.contains("change-prompt(send> )"));
    assert!(r.stdout.contains("clear-query"));
}

// --- cmd_escape_action ---

#[test]
fn cmd_escape_action_from_filter_returns_to_diffview() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "files");
    let filter = state.file("DIFFVIEW_FILTER_FILE", "");
    state.setenv("FZF_QUERY", "--help");
    let r = run(&repo, &state, &stubs, &["escape-action", "filter> "]);
    assert!(r.stdout.contains("change-prompt(diffview> )"));
    assert_eq!(fs::read_to_string(&filter).unwrap(), "--help");
}

#[test]
fn cmd_escape_action_from_filter_in_target_mode() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "target");
    let file_filter = state.file("DIFFVIEW_FILTER_FILE", "file-filter");
    let target_filter = state.file("DIFFVIEW_TARGET_FILTER_FILE", "old-target-filter");
    state.setenv("FZF_QUERY", "--help");
    let r = run(&repo, &state, &stubs, &["escape-action", "filter> "]);
    assert!(r.stdout.contains("change-prompt(target> )"));
    assert_eq!(fs::read_to_string(&target_filter).unwrap(), "--help");
    assert_eq!(fs::read_to_string(&file_filter).unwrap(), "file-filter");
}

#[test]
fn cmd_escape_action_from_target_switches_to_files() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    header_state(&mut state, &repo, "HEAD", "target", "", "false", "false");
    let mode = state.file("DIFFVIEW_MODE_FILE", "target");
    state.file("DIFFVIEW_FILTER_FILE", "saved-filter");

    let r = run(&repo, &state, &stubs, &["escape-action", "target> "]);
    assert_eq!(fs::read_to_string(&mode).unwrap(), "files");
    assert!(r.stdout.contains("disable-search+transform-query("));
    assert!(!r.stdout.contains("rebind(load,"));
    assert!(r.stdout.contains("change-prompt(diffview> )"));
}

#[test]
fn cmd_escape_action_from_send_restores() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.file("DIFFVIEW_FILTER_FILE", "back-to-this");
    let r = run(&repo, &state, &stubs, &["escape-action", "send> "]);
    assert!(r.stdout.contains("change-prompt(diffview> )"));
    assert!(r.stdout.contains("transform-query(cat \"$DIFFVIEW_FILTER_FILE\")"));
}

#[test]
fn load_action_searches_for_the_prompt_filter() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let state = State::new();
    let search = r#"transform-search(cat "$DIFFVIEW_FILTER_FILE")"#;
    for (prompt, action) in [
        ("diffview> ", search),
        ("send> ", search),
        ("target> ", r#"transform-search(cat "$DIFFVIEW_TARGET_FILTER_FILE")"#),
        ("filter> ", ""),
    ] {
        let r = run(&repo, &state, &stubs, &["load-action", prompt]);
        assert_eq!(r.code, 0, "{}", r.stderr);
        assert_eq!(r.stdout.trim_end(), action, "{prompt}");
    }
}

// --- cmd_enter_filter ---

#[test]
fn cmd_enter_filter_emits_search_actions() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let state = State::new();
    let r = run(&repo, &state, &stubs, &["enter-filter"]);
    assert!(r.stdout.contains("enable-search"));
    assert!(r.stdout.contains("change-prompt(filter> )"));
}

// --- header ---

#[test]
fn header_uncommitted_no_changes() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    header_state_default(&mut state, &repo);
    let r = run(&repo, &state, &stubs, &["header"]);
    assert_eq!(r.stdout.trim(), "u");
}

#[test]
fn header_uncommitted_with_stats() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("init.txt", "seed\nadded\n");
    header_state_default(&mut state, &repo);
    let r = run(&repo, &state, &stubs, &["header"]);
    assert_eq!(r.stdout.trim(), "u +1/-0");
}

#[test]
fn header_merge_base() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("init.txt", "changed\n");
    repo.commit_all("second");
    let head = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
    repo.write("init.txt", "changed\nextra\n");
    state.file("DIFFVIEW_TARGET_FILE", &head);
    state.file("DIFFVIEW_MODE_FILE", "files");
    state.file("DIFFVIEW_WS_FILE", "");
    state.file("DIFFVIEW_SBS_FILE", "false");
    state.file("DIFFVIEW_EXCLUDE_FILE", "false");
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    state.setenv("DIFFVIEW_MERGE_BASE_TARGET", &head);
    state.setenv("DIFFVIEW_TARGET", &head);

    let r = run(&repo, &state, &stubs, &["header"]);
    let out = r.stdout.trim();
    assert!(out.starts_with("m "), "got: {}", out);
    assert!(out.contains("+1/-0"));
}

#[test]
fn header_commit_back_range() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("init.txt", "seed\nx\n");
    repo.commit_all("second");
    header_state(&mut state, &repo, "HEAD~1^..HEAD~1", "files", "", "false", "false");
    let r = run(&repo, &state, &stubs, &["header"]);
    assert!(r.stdout.trim().starts_with('~'));
}

#[test]
fn header_flags_only() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    header_state(&mut state, &repo, "HEAD", "files", "-w", "true", "true");
    let r = run(&repo, &state, &stubs, &["header"]);
    assert_eq!(r.stdout.trim(), "s w x · u");
}

#[test]
fn header_flag_order() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    header_state(&mut state, &repo, "HEAD", "files", "-w", "false", "true");
    let r = run(&repo, &state, &stubs, &["header"]);
    assert!(r.stdout.trim().starts_with("w x"));
}

#[test]
fn header_target_mode_omits_target_suffix() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("init.txt", "seed\nx\n");
    header_state(&mut state, &repo, "HEAD", "target", "-w", "false", "false");
    let r = run(&repo, &state, &stubs, &["header"]);
    let out = r.stdout.trim().to_string();
    let rhs = out.split('·').last().unwrap_or("").trim();
    let rhs_words: Vec<&str> = rhs.split_whitespace().collect();
    assert!(!rhs_words.contains(&"u"));
    assert!(out.contains("+1/-0"));
}

// --- generate_list ---

#[test]
fn generate_list_basic() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("src/a.py", &"a\n".repeat(5));
    repo.write("src/b.py", "b\n");
    repo.commit_all("src");
    repo.write("src/a.py", &("aa\n".repeat(5) + "extra\n"));
    repo.write("src/b.py", "b\nadd1\nadd2\n");
    list_env(&mut state, &repo, "HEAD", "false", "");

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    let targets: Vec<&str> = rows.iter().map(|(_, t)| t.as_str()).collect();
    assert!(targets.contains(&"src/a.py"));
    assert!(targets.contains(&"src/b.py"));
}

#[test]
fn generate_list_ws_mode_includes_whitespace_only_change() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("a.txt", "foo bar\n");
    repo.write("b.txt", "x\n");
    repo.commit_all("seed");
    repo.write("a.txt", "foo  bar\n");
    repo.write("b.txt", "y\n");
    list_env(&mut state, &repo, "HEAD", "false", "-w");

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    let targets: Vec<&str> = rows.iter().map(|(_, t)| t.as_str()).collect();
    assert!(targets.contains(&"a.txt"), "whitespace-only change should still appear: {:?}", targets);
    assert!(targets.contains(&"b.txt"));
}

#[test]
fn generate_list_rename_suffix() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("old.py", &"hello\n".repeat(20));
    repo.commit_all("old");
    fs::rename(repo.path.join("old.py"), repo.path.join("new.py")).unwrap();
    list_env(&mut state, &repo, "HEAD", "false", "");

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    assert!(rows.iter().any(|(_, t)| t == "new.py"));
}

#[test]
fn generate_list_viewed_marker_shown_when_hash_matches() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("foo.py", "x\n");
    repo.commit_all("foo");
    repo.write("foo.py", "y\n");
    let h = repo.hash_object("foo.py");
    let viewed = repo.path.join(".git/diff-viewed");
    fs::write(&viewed, format!("{} foo.py\n", h)).unwrap();
    list_env(&mut state, &repo, "HEAD", "false", "");
    state.setenv("DIFFVIEW_VIEWED", viewed.to_string_lossy().as_ref());

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    assert!(rows.iter().any(|(d, t)| d.starts_with("✓ ") && t == "foo.py"),
        "rows: {:?}", rows);
}

#[test]
fn generate_list_viewed_marker_dropped_when_hash_changed() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("foo.py", "x\n");
    repo.commit_all("foo");
    repo.write("foo.py", "y\n");
    let viewed = repo.path.join(".git/diff-viewed");
    fs::write(&viewed, "oldhash foo.py\n").unwrap();
    list_env(&mut state, &repo, "HEAD", "false", "");
    state.setenv("DIFFVIEW_VIEWED", viewed.to_string_lossy().as_ref());

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    assert!(rows.iter().any(|(d, t)| t == "foo.py" && !d.starts_with("✓")));
}

#[test]
fn generate_list_viewed_marker_for_deleted_file() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("foo.py", &"hi\n".repeat(5));
    repo.commit_all("foo");
    fs::remove_file(repo.path.join("foo.py")).unwrap();
    let viewed = repo.path.join(".git/diff-viewed");
    fs::write(&viewed, "DELETED foo.py\n").unwrap();
    list_env(&mut state, &repo, "HEAD", "false", "");
    state.setenv("DIFFVIEW_VIEWED", viewed.to_string_lossy().as_ref());

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    assert!(rows.iter().any(|(d, t)| t == "foo.py" && d.starts_with("✓")));
}

#[test]
fn generate_list_exclude_drops_generated() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("src/a.py", "a\n");
    repo.write("src/generated/b.py", "b\n");
    repo.commit_all("init src");
    repo.write("src/a.py", "aa\n");
    repo.write("src/generated/b.py", "bb\n");
    list_env(&mut state, &repo, "HEAD", "true", "");

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    let targets: Vec<&str> = rows.iter().map(|(_, t)| t.as_str()).collect();
    assert!(targets.contains(&"src/a.py"));
    assert!(!targets.contains(&"src/generated/b.py"));
}

#[test]
fn generate_list_exclude_tests_matches_directory_components() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    let tracked_tests = ["tests/a.rs", "src/foo/__tests__/b.ts"];
    let untracked_tests = ["public/tests/x.sh", "src/test/c.rs"];
    let other_paths = [
        "contest/x",
        "latest/x",
        "selftest/y",
        "src/test_mode.cpp",
        "foo_test.go",
        "Tests/z",
        "tests",
    ];
    let generated = "src/generated/out.rs";

    for path in tracked_tests {
        repo.write(path, "old\n");
    }
    repo.commit_all("add tests");
    fs::remove_dir_all(repo.path.join("tests")).unwrap();
    repo.write("src/foo/__tests__/b.ts", "new\n");
    for path in untracked_tests.into_iter().chain(other_paths).chain([generated]) {
        repo.write(path, "new\n");
    }

    for exclude_generated in [false, true] {
        list_env(&mut state, &repo, "HEAD", &exclude_generated.to_string(), "");
        for exclude_tests in [false, true] {
            state.file("DIFFVIEW_EXCLUDE_TESTS_FILE", &exclude_tests.to_string());
            let r = run(&repo, &state, &stubs, &["list"]);
            assert_eq!(r.code, 0, "{}", r.stderr);
            let targets: Vec<String> = parse_list_rows(&r.stdout).into_iter().map(|(_, t)| t).collect();

            let mut expected = other_paths.to_vec();
            if !exclude_tests {
                expected.extend(tracked_tests);
                expected.extend(untracked_tests);
            }
            if !exclude_generated {
                expected.push(generated);
            }
            expected.sort_unstable();
            assert_eq!(targets, expected, "generated={exclude_generated}, tests={exclude_tests}");
        }
    }
}

#[test]
fn launch_exclude_tests_flag_filters_initial_list() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let state = State::new();
    stubs.add("fzf", "cat");
    repo.write("tests/a.rs", "test\n");
    repo.write("src/b.rs", "code\n");

    for (args, expected) in [
        ([].as_slice(), ["src/b.rs", "tests/a.rs"].as_slice()),
        (["c"].as_slice(), ["src/b.rs"].as_slice()),
    ] {
        let r = run_with(&repo, &state, &stubs, args, &[("TMPDIR", state.dir.to_str().unwrap())]);
        assert_eq!(r.code, 0, "{}", r.stderr);
        let targets: Vec<String> = parse_list_rows(&r.stdout).into_iter().map(|(_, t)| t).collect();
        assert_eq!(targets, expected, "args: {args:?}");
    }
}

#[test]
fn generate_list_untracked_file_gets_line_count() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("new.py", "a\nb\nc\n");
    list_env(&mut state, &repo, "HEAD", "false", "");

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    let m: Vec<&String> = rows.iter().filter(|(_, t)| t == "new.py").map(|(d, _)| d).collect();
    assert!(!m.is_empty(), "rows: {:?}", rows);
    assert!(m[0].contains("(+3/-0)"), "got: {:?}", m[0]);
}

#[test]
fn generate_list_caps_at_500_with_sentinel() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    for i in 0..501 {
        repo.write(&format!("u{:04}.txt", i), "x\n");
    }
    list_env(&mut state, &repo, "HEAD", "false", "");

    let r = run(&repo, &state, &stubs, &["list"]);
    assert_eq!(r.code, 0);
    let rows = parse_list_rows(&r.stdout);
    assert_eq!(rows.len(), 501, "want 1 sentinel + 500 files");
    let (display, target) = &rows[0];
    assert_eq!(target, "__TOO_MANY__");
    let plain = strip_ansi(display);
    assert!(plain.contains("Showing 500 of 501"), "sentinel text: {:?}", plain);
}

#[test]
fn generate_list_no_sentinel_under_cap() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    for i in 0..10 {
        repo.write(&format!("u{:02}.txt", i), "x\n");
    }
    list_env(&mut state, &repo, "HEAD", "false", "");

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    assert!(!rows.iter().any(|(_, t)| t == "__TOO_MANY__"));
}

#[test]
fn generate_list_range_target_skips_untracked() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("tracked.py", "hi\n");
    repo.commit_all("add tracked");
    repo.write("untracked.py", "nope\n");
    list_env(&mut state, &repo, "HEAD^..HEAD", "false", "");

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    let targets: Vec<&str> = rows.iter().map(|(_, t)| t.as_str()).collect();
    assert!(targets.contains(&"tracked.py"));
    assert!(!targets.contains(&"untracked.py"));
}

// --- generate_target_list ---

#[test]
fn generate_target_list_no_merge_base() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_WS_FILE", "");
    state.file("DIFFVIEW_RECENT_LIMIT_FILE", "10");
    state.file("DIFFVIEW_MODE_FILE", "target");
    state.file("DIFFVIEW_TARGET_FILE", "HEAD");
    let head = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
    state.setenv("DIFFVIEW_MERGE_BASE_TARGET", &head);
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    state.setenv("DIFFVIEW_TARGET", "HEAD");

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    let targets: Vec<&str> = rows.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(targets[0], "HEAD");
    let short = repo.git(&["rev-parse", "--short", "HEAD"]).trim().to_string();
    assert!(
        targets.iter().any(|&t| t.ends_with(&format!("..{}", short))),
        "no per-commit row for HEAD: {:?}",
        targets,
    );
}

#[test]
fn generate_target_list_with_merge_base() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    let init = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
    repo.write("x.py", "hi\n");
    repo.commit_all("second");

    state.file("DIFFVIEW_WS_FILE", "");
    state.file("DIFFVIEW_RECENT_LIMIT_FILE", "10");
    state.file("DIFFVIEW_MODE_FILE", "target");
    state.file("DIFFVIEW_TARGET_FILE", "HEAD");
    state.setenv("DIFFVIEW_MERGE_BASE_TARGET", &init);
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    state.setenv("DIFFVIEW_TARGET", "HEAD");

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);
    let displays: Vec<&str> = rows.iter().map(|(d, _)| d.as_str()).collect();
    assert!(displays.iter().any(|d| d.contains("Uncommitted")));
    assert!(displays.iter().any(|d| d.contains("Since merge base")));
}

#[test]
fn generate_target_list_root_commit_target_diffs_cleanly() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_WS_FILE", "");
    state.file("DIFFVIEW_RECENT_LIMIT_FILE", "10");
    state.file("DIFFVIEW_MODE_FILE", "target");
    state.file("DIFFVIEW_TARGET_FILE", "HEAD");
    let head = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
    state.setenv("DIFFVIEW_MERGE_BASE_TARGET", &head);
    state.setenv("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref());
    state.setenv("DIFFVIEW_TARGET", "HEAD");

    let r = run(&repo, &state, &stubs, &["list"]);
    let rows = parse_list_rows(&r.stdout);

    let short = repo.git(&["rev-parse", "--short", "HEAD"]).trim().to_string();
    let row = rows.iter().find(|(_, t)| t.ends_with(&format!("..{}", short)) && t.as_str() != "HEAD");
    let target = row.map(|(_, t)| t.as_str()).unwrap_or_else(|| panic!("no per-commit row found: {:?}", rows));

    let out = std::process::Command::new("git")
        .args(["diff", "--numstat", target])
        .current_dir(&repo.path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git diff failed for root-commit target {:?}: stderr={}",
        target,
        String::from_utf8_lossy(&out.stderr),
    );
}

// --- preview ---

fn run_preview(
    repo: &Repo,
    state: &mut State,
    stubs: &Stubs,
    file: &str,
    target: &str,
    ws: &str,
    sbs: &str,
    mode: &str,
) -> (String, i32) {
    state.file("DIFFVIEW_WS_FILE", ws);
    state.file("DIFFVIEW_CONTEXT_FILE", "4");
    state.file("DIFFVIEW_SBS_FILE", sbs);
    state.file("DIFFVIEW_MODE_FILE", mode);
    state.file("DIFFVIEW_TARGET_FILE", target);
    let r = run_with(
        repo, state, stubs, &["preview", file],
        &[
            ("DIFFVIEW_TOPLEVEL", repo.path.to_string_lossy().as_ref()),
            ("DIFFVIEW_TARGET", target),
            ("FZF_PREVIEW_COLUMNS", "120"),
        ],
    );
    (strip_ansi(&r.stdout), r.code)
}

#[test]
fn preview_empty_file_arg_exits_quietly() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    let (out, code) = run_preview(&repo, &mut state, &stubs, "", "HEAD", "", "false", "files");
    assert_eq!(code, 0);
    assert_eq!(out, "");
}

#[test]
fn preview_files_mode_modified_file() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("init.txt", "seed\nadded\n");
    let (out, code) = run_preview(&repo, &mut state, &stubs, "init.txt", "HEAD", "", "false", "files");
    assert_eq!(code, 0);
    assert!(out.contains("added"), "got: {:?}", out);
}

#[test]
fn preview_files_mode_untracked_file() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("new.txt", "brand new line\n");
    let (out, code) = run_preview(&repo, &mut state, &stubs, "new.txt", "HEAD", "", "false", "files");
    assert_eq!(code, 0);
    assert!(out.contains("brand new line"));
}

#[test]
fn preview_files_mode_range_target() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("init.txt", "seed\nsecond\n");
    repo.commit_all("second");
    let (out, code) = run_preview(&repo, &mut state, &stubs, "init.txt", "HEAD~1..HEAD", "", "false", "files");
    assert_eq!(code, 0);
    assert!(out.contains("second"));
}

#[test]
fn preview_files_mode_renamed_file() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    fs::rename(repo.path.join("init.txt"), repo.path.join("renamed.txt")).unwrap();
    repo.write("renamed.txt", "seed\nextra\n");
    repo.commit_all("rename");
    let (out, code) = run_preview(&repo, &mut state, &stubs, "renamed.txt", "HEAD~1", "", "false", "files");
    assert_eq!(code, 0);
    assert!(out.contains("extra"));
}

#[test]
fn preview_untracked_file_at_renamed_away_path() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.git(&["mv", "init.txt", "renamed.txt"]);
    repo.write("init.txt", "fresh content\n");
    let (out, code) = run_preview(&repo, &mut state, &stubs, "init.txt", "HEAD", "", "false", "files");
    assert_eq!(code, 0);
    assert!(out.contains("fresh content"), "expected new content, got: {out:?}");
    assert!(!out.contains("seed"), "should not show old content as deleted, got: {out:?}");
}

#[test]
fn preview_target_mode_for_commit_range() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("init.txt", "seed\ninline\n");
    repo.commit_all("second");
    let rev = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
    let target = format!("{}^..{}", rev, rev);
    let (out, code) = run_preview(&repo, &mut state, &stubs, &target, &target, "", "false", "target");
    assert_eq!(code, 0);
    assert!(out.contains("inline"));
}

#[test]
fn preview_target_mode_load_more_sentinel_is_noop() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    let (out, code) = run_preview(&repo, &mut state, &stubs, "__LOAD_MORE__", "HEAD", "", "false", "target");
    assert_eq!(code, 0);
    assert_eq!(out, "");
}

#[test]
fn preview_respects_whitespace_flag() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    repo.write("init.txt", "seed   \n");
    let (out_no_ws, _) = run_preview(&repo, &mut state, &stubs, "init.txt", "HEAD", "", "false", "files");
    let mut state2 = State::new();
    let (out_w, _) = run_preview(&repo, &mut state2, &stubs, "init.txt", "HEAD", "-w", "false", "files");
    assert!(out_no_ws.contains("seed"));
    assert!(!out_w.contains("seed") || out_w.trim().is_empty());
}

// --- fzf launch ---

fn launch_binds() -> Vec<String> {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let state = State::new();
    stubs.add(
        "fzf",
        r#"cat >/dev/null
while (($#)); do
    if [[ $1 == --bind ]]; then
        printf '%s\n' "$2"
        shift
    fi
    shift
done"#,
    );
    let r = run_with(&repo, &state, &stubs, &[], &[("TMPDIR", state.dir.to_str().unwrap())]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let me = fs::canonicalize(common::BIN).unwrap();
    let me = me.to_str().unwrap();
    let quoted = format!("'{}'", me.replace('\'', "'\\''"));
    r.stdout
        .lines()
        .map(|line| line.replace(&quoted, "diffview").replace(me, "diffview"))
        .collect()
}

#[test]
fn launch_pins_unchanged_bindings() {
    let mut actual: Vec<_> = launch_binds()
        .into_iter()
        .filter_map(|bind| {
            let (keys, action) = bind.split_once(':').unwrap();
            if matches!(keys, "up" | "down" | "left" | "right" | "j" | "k" | "shift-up" | "shift-down") {
                return None;
            }
            if action == "ignore" {
                let keys: Vec<_> = keys.split(',').filter(|key| !matches!(*key, "j" | "k")).collect();
                return Some(format!("{}:ignore", keys.join(",")));
            }
            Some(bind)
        })
        .collect();
    actual.sort();
    let mut expected = [
        "ctrl-d:preview-half-page-down,ctrl-u:preview-half-page-up",
        "page-down:preview-page-down,page-up:preview-page-up",
        "shift-left:backward-char,shift-right:forward-char",
        "ctrl-right:transform(diffview resize -3 {fzf:prompt})",
        "ctrl-left:transform(diffview resize +3 {fzf:prompt})",
        "focus:reload-sync(diffview list)",
        "ctrl-up:execute-silent(diffview context +3)+reload-sync(diffview list)+refresh-preview",
        "ctrl-down:execute-silent(diffview context -3)+reload-sync(diffview list)+refresh-preview",
        "start:disable-search",
        "load:transform(diffview load-action {fzf:prompt})",
        "a,b,d,e,f,h,i,l,m,n,p,r,t,u,y,z,\
A,B,C,D,E,F,G,H,I,J,K,L,M,N,O,P,Q,R,S,T,U,V,W,X,Y,Z,\
0,1,2,3,4,5,6,7,8,9,space:ignore",
        "o:execute(diffview open {2})+reload-sync(diffview list)+refresh-preview",
        "v:execute-silent(diffview view {2})",
        "w:transform(diffview toggle-ws)",
        "x:transform(diffview toggle-exclude)",
        "c:transform(diffview toggle-exclude-tests)",
        "g:transform(diffview toggle-target {q})",
        "s:transform(diffview toggle-sbs)",
        "q:abort",
        "/:transform(diffview enter-filter {fzf:prompt})",
        "enter:transform(diffview enter-action {fzf:prompt} {q} {2})",
        "esc:transform(diffview escape-action {fzf:prompt})",
        "tab:execute-silent(diffview toggle {2})+reload-sync(diffview list)+transform([[ {1} == ✓* ]] || echo down)",
    ];
    expected.sort();
    assert_eq!(actual, expected);
}

#[test]
fn launch_binds_navigation_keys() {
    let binds = launch_binds();
    for (key, action) in [
        ("up", "transform(diffview nav up {fzf:prompt})"),
        ("down", "transform(diffview nav down {fzf:prompt})"),
        ("left", "transform(diffview nav left {fzf:prompt})"),
        ("right", "transform(diffview nav right {fzf:prompt})"),
        ("j", "preview-down"),
        ("k", "preview-up"),
        ("shift-up", "preview-up"),
        ("shift-down", "preview-down"),
    ] {
        let actions: Vec<_> = binds
            .iter()
            .filter_map(|bind| {
                let (keys, action) = bind.split_once(':').unwrap();
                keys.split(',').any(|name| name == key).then_some(action)
            })
            .collect();
        assert_eq!(actions, [action], "{key}");
    }

    let repo = Repo::new();
    let stubs = Stubs::new();
    let mut state = State::new();
    state.file("DIFFVIEW_MODE_FILE", "files");
    for (args, action) in [
        (["enter-filter"].as_slice(), "unbind"),
        (&["enter-action", "diffview> ", "", "init.txt"], "unbind"),
        (&["escape-action", "filter> "], "rebind"),
        (&["escape-action", "send> "], "rebind"),
        (&["enter-action", "send> ", "", "init.txt"], "rebind"),
    ] {
        let r = run(&repo, &state, &stubs, args);
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
        let (keys, _) = r.stdout
            .split_once(&format!("{action}("))
            .and_then(|(_, rest)| rest.split_once(')'))
            .unwrap_or_else(|| panic!("{args:?}: {}", r.stdout));
        for key in ["j", "k"] {
            assert!(keys.split(',').any(|name| name == key), "{args:?}: {action} missing {key}");
        }
    }
}

// --- state files ---

const STATE_VARS: [&str; 12] = [
    "DIFFVIEW_SIZE_FILE",
    "DIFFVIEW_SEND_FILE",
    "DIFFVIEW_FILTER_FILE",
    "DIFFVIEW_TARGET_FILTER_FILE",
    "DIFFVIEW_CONTEXT_FILE",
    "DIFFVIEW_WS_FILE",
    "DIFFVIEW_EXCLUDE_FILE",
    "DIFFVIEW_EXCLUDE_TESTS_FILE",
    "DIFFVIEW_TARGET_FILE",
    "DIFFVIEW_SBS_FILE",
    "DIFFVIEW_MODE_FILE",
    "DIFFVIEW_RECENT_LIMIT_FILE",
];

/// Files directly under `$TMPDIR/diffview/`, so without the `blobs/` cache.
fn state_files(tmpdir: &Path) -> Vec<PathBuf> {
    fs::read_dir(tmpdir.join("diffview"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_file())
        .collect()
}

fn cached_blob(tmpdir: &Path) -> PathBuf {
    let blob = tmpdir.join("diffview/blobs/cached.rs");
    fs::create_dir_all(blob.parent().unwrap()).unwrap();
    fs::write(&blob, "cached\n").unwrap();
    blob
}

fn send_signal(signal: &str, pid: &str) -> bool {
    Command::new("kill")
        .args([&format!("-{signal}"), pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn wait_for_exit(mut child: Child) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    panic!("diffview still running after 20s");
}

#[test]
fn launch_hands_fzf_its_state_files() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let state = State::new();
    stubs.add(
        "fzf",
        &format!(
            r#"cat >/dev/null
for var in {}; do
    [[ -f "${{!var}}" ]] && printf '%s\t%s\t%s\n' "$var" "${{!var}}" "$(<"${{!var}}")"
done"#,
            STATE_VARS.join(" ")
        ),
    );

    for (args, expected) in [
        ([].as_slice(), ["80", "", "", "", "4", "", "false", "false", "HEAD", "false", "files", "10"]),
        (&["w", "x", "c", "s", "t"], ["80", "", "", "", "4", "-w", "true", "true", "HEAD", "true", "target", "10"]),
    ] {
        let r = run_with(&repo, &state, &stubs, args, &[("TMPDIR", state.dir.to_str().unwrap())]);
        let rows: Vec<Vec<&str>> = r.stdout.lines().map(|l| l.split('\t').collect()).collect();
        let vars: Vec<&str> = rows.iter().map(|row| row[0]).collect();
        let contents: Vec<&str> = rows.iter().map(|row| row[2]).collect();
        assert_eq!(vars, STATE_VARS, "args: {args:?}");
        assert_eq!(contents, expected, "args: {args:?}");
        for row in &rows {
            assert_eq!(Path::new(row[1]).parent().unwrap(), state.dir.join("diffview"), "{}", row[0]);
        }
    }
}

#[test]
fn nested_launch_initializes_against_its_own_repo() {
    let outer = Repo::new();
    let inner = Repo::new();
    let base = inner.git(&["rev-parse", "HEAD"]).trim().to_string();
    inner.git(&["checkout", "-qb", "feature"]);
    inner.write("init.txt", "changed\n");
    inner.commit_all("Advance feature");
    let stubs = Stubs::new();
    stubs.add("fzf", r#"cat >/dev/null
printf '%s\n' "$(<"$DIFFVIEW_TARGET_FILE")" "$(<"$DIFFVIEW_WS_FILE")" \
    "$(<"$DIFFVIEW_EXCLUDE_FILE")" "$DIFFVIEW_TOPLEVEL" "$DIFFVIEW_VIEWED""#);
    let mut state = State::new();
    state.setenv("DIFFVIEW_TARGET", "HEAD");
    state.setenv("DIFFVIEW_TOPLEVEL", outer.path.to_str().unwrap());
    state.setenv("DIFFVIEW_VIEWED", outer.path.join(".git/diff-viewed").to_str().unwrap());
    let r = run(&inner, &state, &stubs, &["m", "w", "x"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout, format!("{base}\n-w\ntrue\n{}\n.git/diff-viewed\n", inner.path.display()));
}

#[test]
fn fzf_exit_removes_state_files_and_keeps_its_status() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    for code in [0, 130] {
        let state = State::new();
        let blob = cached_blob(&state.dir);
        stubs.add("fzf", &format!("cat >/dev/null; exit {code}"));
        let r = run_with(&repo, &state, &stubs, &[], &[("TMPDIR", state.dir.to_str().unwrap())]);
        assert_eq!(r.code, code, "{}", r.stderr);
        assert_eq!(state_files(&state.dir), Vec::<PathBuf>::new(), "fzf exit {code}");
        assert!(blob.exists());
    }
}

/// Launches diffview with `sleep` for an fzf, signals diffview once that runs,
/// and checks what is left. `setup` runs in the stub before it turns into `sleep`.
fn check_signal_cleanup(signal: &str, number: i32, setup: &str) {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let state = State::new();
    let blob = cached_blob(&state.dir);
    let pid_file = stubs.logdir.join("fzf.pid");
    stubs.add(
        "fzf",
        &format!("{setup}\necho $$ > {0}.tmp; mv {0}.tmp {0}; exec sleep 60", pid_file.display()),
    );
    let child = command(&repo, &state, &stubs, &[], &[("TMPDIR", state.dir.to_str().unwrap())])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !pid_file.exists() {
        assert!(Instant::now() < deadline, "fzf never started");
        sleep(Duration::from_millis(10));
    }
    let fzf_pid = fs::read_to_string(&pid_file).unwrap();
    assert_eq!(state_files(&state.dir).len(), STATE_VARS.len());

    assert!(send_signal(signal, &child.id().to_string()));
    let status = wait_for_exit(child);

    assert_eq!(status.code(), Some(128 + number), "SIG{signal}: {status}");
    assert_eq!(state_files(&state.dir), Vec::<PathBuf>::new(), "SIG{signal}");
    assert!(!send_signal("0", fzf_pid.trim()), "SIG{signal}: fzf still running");
    assert!(blob.exists());
}

#[test]
fn signal_removes_state_files_and_stops_fzf() {
    for (signal, number) in [("HUP", 1), ("INT", 2), ("TERM", 15)] {
        check_signal_cleanup(signal, number, "");
    }
}

/// Real fzf acts on SIGTERM only once the editor it runs for `o` has closed.
#[test]
fn signal_stops_an_fzf_that_does_not_react_to_sigterm() {
    check_signal_cleanup("TERM", 15, "trap '' TERM");
}

/// A file size limit makes the write of one long value fail, after others worked.
#[test]
fn failed_setup_removes_the_state_files_it_made() {
    let repo = Repo::new();
    let state = State::new();
    let stubs = Stubs::new();
    stubs.add("git", r#"if [[ "$1" == merge-base ]]; then printf '%04096d\n' 1; else exec /usr/bin/git "$@"; fi"#);
    stubs.add("fzf", "cat >/dev/null");
    let path = format!("{}:{}", stubs.dir.display(), std::env::var("PATH").unwrap());
    let out = Command::new("bash")
        .args(["-c", r#"trap '' XFSZ; ulimit -f 1; exec "$0" m"#, common::BIN])
        .current_dir(&repo.path)
        .env("PATH", path)
        .env("TMPDIR", &state.dir)
        .env("DIFFVIEW_TARGET", "HEAD")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("DIFFVIEW_TARGET_FILE"), "{stderr}");
    assert_eq!(state_files(&state.dir), Vec::<PathBuf>::new());
}

/// SIGKILL leaves the files behind, and a later run can get the same pid.
#[test]
fn launch_skips_a_state_file_left_under_its_pid() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let state = State::new();
    stubs.add("fzf", "cat >/dev/null; echo ran");
    fs::create_dir(state.dir.join("diffview")).unwrap();
    let path = format!("{}:{}", stubs.dir.display(), std::env::var("PATH").unwrap());
    let out = Command::new("bash")
        .args(["-c", r#"echo stale > "$TMPDIR/diffview/$$-3"; exec "$0""#, common::BIN])
        .current_dir(&repo.path)
        .env("PATH", path)
        .env("TMPDIR", &state.dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.stdout, b"ran\n");
    let left = state_files(&state.dir);
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(fs::read_to_string(&left[0]).unwrap(), "stale\n");
}

/// The git stub signals diffview from the first git call made once the state
/// files exist, which is before fzf starts.
#[test]
fn signal_before_fzf_starts_removes_state_files() {
    let repo = Repo::new();
    let stubs = Stubs::new();
    let state = State::new();
    stubs.add("fzf", "exec sleep 60");
    stubs.add(
        "git",
        r#"compgen -G "$TMPDIR/diffview/$PPID-*" >/dev/null && kill -TERM "$PPID"
PATH=${PATH#*:} exec git "$@""#,
    );

    let child = command(&repo, &state, &stubs, &[], &[("TMPDIR", state.dir.to_str().unwrap())])
        .spawn()
        .unwrap();
    let status = wait_for_exit(child);

    assert_eq!(status.code(), Some(143), "{status}");
    assert_eq!(state_files(&state.dir), Vec::<PathBuf>::new());
}
