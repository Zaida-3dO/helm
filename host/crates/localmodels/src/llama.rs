//! A llama.cpp server (`llama-server`): its launch options, and the command line Helm starts it
//! with when its settings name a program and a model file.
//!
//! The launch options are one line the user types, split on spaces with double quotes grouping.
//! Leading `NAME=value` words become environment for the server (this is how a second server
//! with thinking switched off sets `LLAMA_ARG_THINK_BUDGET=0`). Some options are refused, because
//! Helm sets them from other fields (the model, the address, the key) or because they would make
//! the server fetch a model from the internet: Helm never starts a download.
//!
//! The key never goes on the command line, where any program on the machine could read it: it
//! goes in the child's environment as `LLAMA_API_KEY`, the name llama-server reads it from.

use crate::settings::Server;
use std::path::{Path, PathBuf};

/// The longest the launch options may be, in characters.
pub const MAX_ARGS: usize = 1_000;

/// The environment variable llama-server reads its key from.
pub const KEY_ENV: &str = "LLAMA_API_KEY";

/// What a start runs: the program, its words, the environment it adds, and the folder it starts
/// in (the program's own).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub folder: PathBuf,
}

/// The launch options split into words: spaces separate, double quotes group (and are removed).
pub fn split_args(raw: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in raw.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if quoted {
        return Err("a double quote is not closed".into());
    }
    if any {
        out.push(cur);
    }
    Ok(out)
}

/// A leading `NAME=value` word: the name is upper-case letters, digits and `_`.
fn env_word(w: &str) -> Option<(&str, &str)> {
    let (name, value) = w.split_once('=')?;
    let ok = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    ok.then_some((name, value))
}

/// Options Helm sets itself, or that would make the server fetch a model.
const REFUSED: &[&str] = &[
    "-m",
    "-md",
    "-mu",
    "-mmu",
    "-dr",
    "--host",
    "--port",
    "--api-key",
    "--api-key-file",
    "--docker-repo",
    "--mmproj-url",
];

/// Option prefixes refused the same way: every Hugging Face option, and every model, model-url,
/// models-dir and models-preset spelling.
const REFUSED_PREFIXES: &[&str] = &[
    "-hf",
    "--hf",
    "--model",
    "--spec-draft-model",
    "--spec-draft-hf",
];

fn refused_flag(word: &str) -> bool {
    let flag = word.split_once('=').map_or(word, |(f, _)| f);
    REFUSED.contains(&flag) || REFUSED_PREFIXES.iter().any(|p| flag.starts_with(p))
}

/// An environment name that would do what a refused option does.
fn refused_env(name: &str) -> bool {
    if matches!(name, "LLAMA_API_KEY" | "HF_TOKEN") || name.starts_with("HF_") {
        return true;
    }
    let Some(rest) = name.strip_prefix("LLAMA_ARG_") else {
        return false;
    };
    rest.contains("API_KEY")
        || rest.split('_').any(|part| {
            matches!(
                part,
                "MODEL" | "MODELS" | "HOST" | "PORT" | "HF" | "URL" | "DOCKER"
            )
        })
}

/// Launch options as checked: the environment words (name, value), then the options.
pub type CheckedArgs = (Vec<(String, String)>, Vec<String>);

/// Launch options checked: the environment words, then the options. `Err` names the word.
pub fn check_args(raw: &str) -> Result<CheckedArgs, String> {
    if raw.chars().count() > MAX_ARGS {
        return Err(format!(
            "the launch options can be at most {MAX_ARGS} characters"
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err("the launch options must be one line".into());
    }
    let words = split_args(raw).map_err(|e| format!("in the launch options, {e}"))?;
    let mut env = Vec::new();
    let mut rest = words.as_slice();
    while let Some((first, tail)) = rest.split_first() {
        let Some((name, value)) = env_word(first) else {
            break;
        };
        if refused_env(name) {
            return Err(format!(
                "the launch options can't set {name}: Helm sets the model, address and key from their own fields, and never lets a server download a model"
            ));
        }
        env.push((name.to_owned(), value.to_owned()));
        rest = tail;
    }
    if let Some(bad) = rest.iter().find(|w| refused_flag(w)) {
        let flag = bad.split_once('=').map_or(bad.as_str(), |(f, _)| f);
        return Err(format!(
            "the launch options can't hold {flag}: Helm sets the model, address and key from their own fields, and never lets a server download a model"
        ));
    }
    Ok((env, rest.to_vec()))
}

/// The value given for any of `names` (`-a x`, `--alias x` or `--alias=x`).
fn value_of<'a>(words: &'a [String], names: &[&str]) -> Option<&'a str> {
    let mut it = words.iter();
    while let Some(w) = it.next() {
        if names.contains(&w.as_str()) {
            return it.next().map(String::as_str);
        }
        if let Some((f, v)) = w.split_once('=') {
            if names.contains(&f) {
                return Some(v);
            }
        }
    }
    None
}

/// A file's name without its folder and without `.gguf`.
pub fn stem(file: &str) -> String {
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    match name.len().checked_sub(5) {
        Some(i) if name.is_char_boundary(i) && name[i..].eq_ignore_ascii_case(".gguf") => {
            name[..i].to_owned()
        }
        _ => name.to_owned(),
    }
}

fn words_of(server: &Server) -> (Vec<(String, String)>, Vec<String>) {
    server
        .args
        .as_deref()
        .and_then(|a| check_args(a).ok())
        .unwrap_or_default()
}

/// The name the server lists its model under while Helm cannot ask it: the alias in the launch
/// options, else the model file's name (Helm adds that as the alias), else the saved model name.
pub fn expected_model(server: &Server) -> Option<String> {
    let (env, words) = words_of(server);
    if let Some(a) = value_of(&words, &["-a", "--alias"]) {
        return Some(a.to_owned());
    }
    if let Some((_, a)) = env.iter().find(|(n, _)| n == "LLAMA_ARG_ALIAS") {
        return Some(a.clone());
    }
    server
        .model_file
        .as_deref()
        .map(stem)
        .filter(|s| !s.is_empty())
        .or_else(|| server.model.clone())
}

/// The context window the launch options ask for (`-c`, `--ctx-size`), when they name one.
pub fn context_from_args(server: &Server) -> Option<u64> {
    let (env, words) = words_of(server);
    value_of(&words, &["-c", "--ctx-size"])
        .or_else(|| {
            env.iter()
                .find(|(n, _)| n == "LLAMA_ARG_CTX_SIZE")
                .map(|(_, v)| v.as_str())
        })
        .and_then(|v| v.parse().ok())
        .filter(|n| *n > 0)
}

/// Whether the launch options load a vision projector (`--mmproj` / `-mm`, or the matching
/// environment word), so the model can look at pictures once it runs.
pub fn loads_projector(server: &Server) -> bool {
    let (env, words) = words_of(server);
    value_of(&words, &["-mm", "--mmproj"])
        .or_else(|| {
            env.iter()
                .find(|(n, _)| n == "LLAMA_ARG_MMPROJ")
                .map(|(_, v)| v.as_str())
        })
        .is_some_and(|v| !v.trim().is_empty())
}

/// Whether Helm starts this server itself when a chat needs it: it is set to, and its program
/// and model file are named.
pub fn managed(server: &Server) -> bool {
    server.auto_start && server.program.is_some() && server.model_file.is_some()
}

/// What one token of the context window takes in graphics memory, in bytes, with a 16-bit cache
/// for keys and values. A cautious figure for a mid-size model: the real one depends on the
/// model's layers and heads, which Helm does not read.
const CONTEXT_BYTES_PER_TOKEN: u64 = 128 * 1024;

/// The graphics memory the server takes, in bytes: the figure in its settings, else its model
/// files' size and half again (the working buffers and a small window), or, when the launch
/// options set a window large enough that its cache takes more than that, the files with a fifth
/// for the buffers and the window's cache on top; else `fallback_gb`.
pub fn need_bytes(server: &Server, fallback_gb: u32) -> u64 {
    const GB: u64 = 1024 * 1024 * 1024;
    if let Some(n) = server.need_gb {
        return u64::from(n) * GB;
    }
    let size = |f: &Option<String>| {
        f.as_deref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
    };
    match size(&server.model_file) {
        Some(m) => {
            let files = m + size(&server.draft_file).unwrap_or(0);
            let small_window = files / 2 * 3;
            match window_bytes(server) {
                Some(w) => small_window.max(files + files / 5 + w),
                None => small_window,
            }
        }
        None => u64::from(fallback_gb) * GB,
    }
}

/// The memory the context window set in the launch options takes, cache type included; `None`
/// when the options set no window.
fn window_bytes(server: &Server) -> Option<u64> {
    let tokens = context_from_args(server)?;
    let (env, words) = words_of(server);
    let bits = |flags: &[&str], var: &str| {
        let kind = value_of(&words, flags)
            .or_else(|| env.iter().find(|(n, _)| n == var).map(|(_, v)| v.as_str()));
        match kind {
            Some("f32") => 32,
            Some("q8_0") => 9,
            Some("q5_0" | "q5_1") => 6,
            Some("q4_0" | "q4_1" | "iq4_nl") => 5,
            _ => 16,
        }
    };
    let keys = bits(&["-ctk", "--cache-type-k"], "LLAMA_ARG_CACHE_TYPE_K");
    let values = bits(&["-ctv", "--cache-type-v"], "LLAMA_ARG_CACHE_TYPE_V");
    Some(tokens.saturating_mul(CONTEXT_BYTES_PER_TOKEN * (keys + values) / 32))
}

/// The host and port to listen on, from the server's plain address (`http://127.0.0.1:8080`);
/// `[::1]` is given without its brackets.
fn host_port(base_url: &str) -> Option<(String, String)> {
    let rest = base_url.strip_prefix("http://")?;
    let (host, port) = rest.rsplit_once(':')?;
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    Some((host.to_owned(), port.to_owned()))
}

/// The start: `<program> -m <model> [-md <draft>] --host <h> --port <p> [--alias <stem>]
/// [--jinja] <options>`. `--alias` is added unless the options give one, so the listed name is
/// short and stable; `--jinja` (which tool calls need) unless they say `--jinja` or `--no-jinja`.
/// The key, when there is one, goes in the environment only.
pub fn launch_plan(server: &Server, key: Option<&str>) -> Result<Plan, String> {
    let program = server
        .program
        .as_deref()
        .ok_or("no program is set to start it with")?;
    let model = server
        .model_file
        .as_deref()
        .ok_or("no model file is set for it")?;
    let (mut env, words) = match server.args.as_deref() {
        Some(a) => check_args(a)?,
        None => Default::default(),
    };
    let (host, port) =
        host_port(&server.base_url).ok_or("its address has no host and port to listen on")?;
    let mut args = vec!["-m".to_owned(), model.to_owned()];
    if let Some(d) = server.draft_file.as_deref() {
        args.extend(["-md".to_owned(), d.to_owned()]);
    }
    args.extend(["--host".to_owned(), host, "--port".to_owned(), port]);
    let has_env = |n: &str| env.iter().any(|(k, _)| k == n);
    let aliased = value_of(&words, &["-a", "--alias"]).is_some()
        || words.iter().any(|w| w == "-a" || w == "--alias")
        || has_env("LLAMA_ARG_ALIAS");
    if !aliased {
        args.extend(["--alias".to_owned(), stem(model)]);
    }
    let jinja =
        words.iter().any(|w| w == "--jinja" || w == "--no-jinja") || has_env("LLAMA_ARG_JINJA");
    if !jinja {
        args.push("--jinja".to_owned());
    }
    args.extend(words);
    if let Some(k) = key.filter(|k| !k.is_empty()) {
        env.push((KEY_ENV.to_owned(), k.to_owned()));
    }
    let program = PathBuf::from(program);
    let folder = program
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(Plan {
        program,
        args,
        env,
        folder,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_chats::types::LocalServerKind;

    fn server(url: &str, model: &str, draft: Option<&str>, args: Option<&str>) -> Server {
        Server {
            id: "llama".into(),
            name: "llama.cpp".into(),
            kind: LocalServerKind::Llamacpp,
            base_url: url.into(),
            enabled: true,
            model: None,
            auto_start: true,
            folder: None,
            preset: None,
            chat_cap: None,
            program: Some("C:/llama/llama-server.exe".into()),
            model_file: Some(model.into()),
            draft_file: draft.map(str::to_owned),
            args: args.map(str::to_owned),
            need_gb: None,
        }
    }

    #[test]
    fn the_launch_plan_sets_model_address_alias_and_jinja_and_keeps_the_key_off_the_command_line() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        for (srv, key, args, env) in [
            // The plain case: alias from the file name, --jinja added, the key in the environment.
            (
                server("http://127.0.0.1:8080", "C:/models/example-30b-q4_k_m.gguf", None, None),
                Some("sk-secret"),
                s(&["-m", "C:/models/example-30b-q4_k_m.gguf", "--host", "127.0.0.1", "--port", "8080", "--alias", "example-30b-q4_k_m", "--jinja"]),
                vec![(KEY_ENV.to_owned(), "sk-secret".to_owned())],
            ),
            // [::1] listens without brackets; a draft model; the user's own alias and --no-jinja stay.
            (
                server("http://[::1]:9000", "C:/models/a.gguf", Some("C:/models/d.gguf"), Some("-a mine --no-jinja -ngl 999")),
                None,
                s(&["-m", "C:/models/a.gguf", "-md", "C:/models/d.gguf", "--host", "::1", "--port", "9000", "-a", "mine", "--no-jinja", "-ngl", "999"]),
                vec![],
            ),
            // Environment words lead; quotes group a path with spaces; --alias=x counts as an alias.
            (
                server("http://localhost:8081", "C:\\models\\b.GGUF", None, Some("LLAMA_ARG_THINK_BUDGET=0 --alias=b2 --chat-template-file \"C:/my files/t.jinja\" --jinja")),
                Some(""),
                s(&["-m", "C:\\models\\b.GGUF", "--host", "localhost", "--port", "8081", "--alias=b2", "--chat-template-file", "C:/my files/t.jinja", "--jinja"]),
                vec![("LLAMA_ARG_THINK_BUDGET".to_owned(), "0".to_owned())],
            ),
        ] {
            let plan = launch_plan(&srv, key).unwrap();
            assert_eq!(plan.args, args, "{srv:?}");
            assert_eq!(plan.env, env, "{srv:?}");
            assert_eq!(plan.program, PathBuf::from("C:/llama/llama-server.exe"));
            assert_eq!(plan.folder, PathBuf::from("C:/llama"));
            assert!(!plan.args.iter().any(|a| a.contains("sk-secret")), "the key is never an argument");
        }
        // The name listed while it is down: the alias given, else the file's name.
        let named = server(
            "http://127.0.0.1:8080",
            "C:/models/a.gguf",
            None,
            Some("-ngl 99 --alias x -c 32768"),
        );
        assert_eq!(expected_model(&named).as_deref(), Some("x"));
        assert_eq!(context_from_args(&named), Some(32_768));
        let plain = server("http://127.0.0.1:8080", "C:/models/a.gguf", None, None);
        assert_eq!(expected_model(&plain).as_deref(), Some("a"));
        assert_eq!(context_from_args(&plain), None);
        // Options Helm sets itself, or that would download, are refused by name; others pass.
        for (raw, refused) in [
            (
                "-ngl 999 -fa on --jinja -c 131072 -ctk q8_0 -ctv q8_0 --reasoning-effort high",
                None,
            ),
            ("LLAMA_ARG_THINK_BUDGET=0 -ngl 99", None),
            ("--port 9", Some("--port")),
            ("--host=0.0.0.0", Some("--host")),
            ("-m C:/x.gguf", Some("-m")),
            ("-hf user/repo", Some("-hf")),
            ("-hfr user/repo", Some("-hfr")),
            ("--hf-file x.gguf", Some("--hf-file")),
            ("-mu https://example.test/x.gguf", Some("-mu")),
            (
                "--model-url https://example.test/x.gguf",
                Some("--model-url"),
            ),
            ("--models-dir C:/models", Some("--models-dir")),
            ("--api-key k", Some("--api-key")),
            ("LLAMA_ARG_PORT=9 -ngl 1", Some("LLAMA_ARG_PORT")),
            ("LLAMA_ARG_HF_REPO=u/r", Some("LLAMA_ARG_HF_REPO")),
            ("LLAMA_ARG_MODEL_URL=x", Some("LLAMA_ARG_MODEL_URL")),
            ("LLAMA_API_KEY=k", Some("LLAMA_API_KEY")),
            ("-ngl 1 \"unclosed", Some("double quote")),
        ] {
            match (check_args(raw), refused) {
                (Ok(_), None) => {}
                (Err(e), Some(w)) => assert!(e.contains(w), "{raw}: {e}"),
                (got, want) => panic!("{raw}: {got:?} vs {want:?}"),
            }
        }
        assert!(check_args(&"x".repeat(MAX_ARGS + 1)).is_err());
        // An environment word after the first option is an ordinary word, not environment.
        assert_eq!(
            check_args("-ngl 1 FOO=bar").unwrap(),
            (vec![], s(&["-ngl", "1", "FOO=bar"]))
        );
    }

    #[test]
    fn the_memory_a_server_needs_counts_the_context_window_its_options_set() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, len: usize| {
            let path = dir.path().join(name);
            std::fs::write(&path, vec![0u8; len]).unwrap();
            path.to_string_lossy().into_owned()
        };
        // A model of 1,000,000 bytes and a draft of 200,000: 1,800,000 with half again, and a
        // window of 131,072 tokens takes 128 KiB a token with a 16-bit cache.
        let (model, draft) = (file("m.gguf", 1_000_000), file("d.gguf", 200_000));
        let with = |args: Option<&str>, need_gb: Option<u32>| Server {
            need_gb,
            ..server("http://127.0.0.1:8080", &model, Some(&draft), args)
        };
        for (args, need_gb, want) in [
            // The figure in the settings wins over everything the options say.
            (Some("-c 131072"), Some(12), 12 * GIB),
            // No window set, or one too small to matter: the files and half again.
            (None, None, 1_800_000),
            (Some("-ngl 99"), None, 1_800_000),
            (Some("-c 2"), None, 1_800_000),
            // A window that matters: the files, a fifth for buffers, and its cache.
            (Some("-c 4096"), None, 1_200_000 + 240_000 + 4096 * 131_072),
            (
                Some("--ctx-size=131072"),
                None,
                1_200_000 + 240_000 + 131_072 * 131_072,
            ),
            // A smaller cache type takes less: 9 bits a value against 16, for keys and values.
            (
                Some("-c 131072 -ctk q8_0 -ctv q8_0"),
                None,
                1_200_000 + 240_000 + 131_072 * 73_728,
            ),
            (
                Some("LLAMA_ARG_CACHE_TYPE_K=q4_0 --cache-type-v q8_0 -c 131072"),
                None,
                1_200_000 + 240_000 + 131_072 * (131_072 * 14 / 32),
            ),
        ] {
            assert_eq!(need_bytes(&with(args, need_gb), 20), want, "{args:?}");
        }
        // Model files that are not there: the fallback figure.
        let gone = Server {
            model_file: Some(dir.path().join("none.gguf").to_string_lossy().into_owned()),
            ..with(Some("-c 131072"), None)
        };
        assert_eq!(need_bytes(&gone, 20), 20 * GIB);
    }
}
