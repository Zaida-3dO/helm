//! A check for text that looks like a credential, for anything that is about to be stored where
//! others read it or sent off this PC; and [`secret_path`], the well-known places credentials
//! live on disk, for anything about to hand a file across.
//!
//! It errs towards holding text back: a false hit costs one note or passage, a miss leaks a key.

/// Well-known places credentials live: any path touching these directories, or ending in these
/// file names or shapes (sign-in and token stores, ssh and cloud keys, `.env` files, key files).
/// A file like this is refused wherever its bytes may leave this PC — over a device line or to
/// an outside service.
pub fn secret_path(path: &std::path::Path) -> bool {
    const DIRS: [&str; 8] = [
        ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".config", ".gcloud",
    ];
    const FILES: [&str; 18] = [
        ".credentials.json",
        "credentials.json",
        ".netrc",
        "_netrc",
        ".npmrc",
        ".pypirc",
        ".pgpass",
        ".git-credentials",
        "auth.json",
        "token.json",
        "secrets.json",
        // The browsers' saved passwords and sign-in cookies.
        "login data",
        "login data for account",
        "cookies",
        "web data",
        "logins.json",
        "key4.db",
        "cookies.sqlite",
    ];
    // Windows ignores a name's trailing dots and spaces and everything from a stream's `:`, so
    // `.credentials.json.` and `.credentials.json::$DATA` open the same file and must match too.
    let parts: Vec<String> = path
        .components()
        .map(|c| {
            let p = c.as_os_str().to_string_lossy().to_lowercase();
            let p = match c {
                std::path::Component::Normal(_) => p.split(':').next().unwrap_or("").to_owned(),
                _ => p,
            };
            p.trim_end_matches(['.', ' ']).to_owned()
        })
        .collect();
    let n = parts.len();
    parts.iter().any(|p| DIRS.contains(&p.as_str()))
        // The GitHub CLI keeps its sign-in in `gh\hosts.yml` (`GitHub CLI\hosts.yml` on Windows).
        || (n >= 2 && parts[n - 1] == "hosts.yml" && matches!(parts[n - 2].as_str(), "gh" | "github cli"))
        || parts.last().is_some_and(|n| {
            FILES.contains(&n.as_str())
                || n == ".env"
                || n.starts_with(".env.")
                || n.starts_with("id_rsa")
                || n.starts_with("id_ed25519")
                || n.starts_with("id_ecdsa")
                || n.ends_with(".pem")
                || n.ends_with(".ppk")
                || n.ends_with(".pfx")
                || n.ends_with(".p12")
                || n.ends_with(".kdbx")
        })
}

/// Why a file may not leave this PC.
#[derive(Debug, PartialEq, Eq)]
pub enum OutboundRefusal {
    /// Not a plain local file path; says which rule it broke.
    NotPlain(&'static str),
    /// A place where sign-in keys or other credentials live, as written or once resolved.
    Secret,
    /// Nothing the file system can resolve is there.
    Missing,
}

/// The path a file may be read from to send off this PC, or why not. Only a plain local drive
/// path passes: no network share (opening one offers the user's sign-in to that server), no
/// `\\?\` or `\\.\` namespace, no alternate data stream, no `.` or `..`, and no name ending in a
/// dot or a space (Windows drops those, so `x.json.` opens `x.json`). The path as written and the
/// path the file system resolves it to (a short 8.3 name, a link, a junction) must both be clear
/// of [`secret_path`], and the resolved one must still be a local drive path. Returns the
/// resolved path, which is what should be read.
pub fn admit_outbound_file(path: &std::path::Path) -> Result<std::path::PathBuf, OutboundRefusal> {
    let raw = path.to_string_lossy();
    let checked =
        helm_platform::pathgate::check(&raw).map_err(|r| OutboundRefusal::NotPlain(r.message()))?;
    if checked
        .components()
        .any(|c| matches!(c, std::path::Component::Normal(s) if s.to_string_lossy().ends_with(['.', ' '])))
    {
        return Err(OutboundRefusal::NotPlain(
            "A name in the path ends in a dot or a space.",
        ));
    }
    if secret_path(&checked) {
        return Err(OutboundRefusal::Secret);
    }
    let resolved = std::fs::canonicalize(&checked).map_err(|_| OutboundRefusal::Missing)?;
    // `canonicalize` answers in the `\\?\` form on Windows; a local drive keeps its letter after
    // it, anything else (`\\?\UNC\…`, a volume name) is not a plain local path.
    let plain = {
        let s = resolved.to_string_lossy();
        match s.strip_prefix(r"\\?\") {
            Some(rest) => std::path::PathBuf::from(rest),
            None => resolved.clone(),
        }
    };
    helm_platform::pathgate::check(&plain.to_string_lossy())
        .map_err(|r| OutboundRefusal::NotPlain(r.message()))?;
    if secret_path(&plain) {
        return Err(OutboundRefusal::Secret);
    }
    Ok(plain)
}

/// Words that name a secret; a name that ends with one of them, followed by `=` or `:` and a
/// value, is a credential line (`api_key = …`, `export GITHUB_TOKEN=…`, `_authToken=…`).
const KEY_NAMES: &[&str] = &[
    "password",
    "passwd",
    "_pass",
    "_pwd",
    "secret",
    "secret_key",
    "secret-key",
    "cookie",
    "sessionid",
    "session_id",
    "authorization",
    "api_key",
    "apikey",
    "api-key",
    "token",
    "access_key",
    "private_key",
    "credentials",
];

/// Token shapes that carry a long run of letters and digits straight after them.
const PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "glpat-",
    "sk-ant-",
    "sk-proj-",
    "sk-",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "xoxe-",
    "xoxs-",
    "hf_",
    "npm_",
    "ya29.",
    "gocspx-",
    "akia",
    "asia",
    "aiza",
];

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '=')
}

fn has_prefixed_token(lower: &str, p: &str) -> bool {
    lower.match_indices(p).any(|(i, _)| {
        // A prefix inside a longer word (`task-…`) is not a token.
        let before = lower[..i].chars().next_back();
        if before.is_some_and(|c| c.is_ascii_alphanumeric()) {
            return false;
        }
        lower[i + p.len()..]
            .chars()
            .take_while(|c| is_token_char(*c))
            .count()
            >= if p == "sk-" { 20 } else { 12 }
    })
}

/// `scheme://user:password@host`, the shape of a stored git or package credential.
fn has_url_login(lower: &str) -> bool {
    lower.match_indices("://").any(|(i, _)| {
        let rest = &lower[i + 3..];
        let end = rest
            .find(|c: char| c == '/' || c.is_whitespace())
            .unwrap_or(rest.len());
        let authority = &rest[..end];
        authority
            .split_once('@')
            .is_some_and(|(user, _)| user.split_once(':').is_some_and(|(_, pw)| pw.len() >= 3))
    })
}

/// A Telegram bot token: 8 to 10 digits, a colon, then a run of 30 or more letters, digits,
/// `_` and `-` (also inside `https://api.telegram.org/bot<token>/`).
fn has_bot_token(lower: &str) -> bool {
    let b = lower.as_bytes();
    b.iter().enumerate().any(|(i, c)| {
        if *c != b':' {
            return false;
        }
        let digits = b[..i]
            .iter()
            .rev()
            .take_while(|d| d.is_ascii_digit())
            .count();
        (8..=10).contains(&digits)
            && b[i + 1..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                .count()
                >= 30
    })
}

/// A JSON web token: `eyJ…` then `.eyJ…` (a header and a payload, both base64 of a JSON object).
fn has_jwt(lower: &str) -> bool {
    lower.match_indices("eyj").any(|(i, _)| {
        if lower[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            return false;
        }
        let rest = &lower[i..];
        let head = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
            .unwrap_or(rest.len());
        head >= 10 && rest[head..].starts_with(".eyj")
    })
}

/// `Basic <base64>`, the HTTP login header: a run of 16 or more token characters with a digit or
/// a base64 sign in it (so a sentence that says "basic configuration" passes).
fn has_basic_login(lower: &str) -> bool {
    lower.match_indices("basic ").any(|(i, _)| {
        if lower[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            return false;
        }
        let run: String = lower[i + 6..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
            .collect();
        run.len() >= 16
            && run
                .chars()
                .any(|c| c.is_ascii_digit() || matches!(c, '+' | '/' | '='))
    })
}

/// A netrc entry: `machine host login name password value` on one line.
fn is_netrc_line(line: &str) -> bool {
    line.contains("machine ")
        && line.contains("login ")
        && line.match_indices("password ").any(|(i, _)| {
            line[i + 9..]
                .split_whitespace()
                .next()
                .is_some_and(|v| v.len() >= 4)
        })
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// A `name = value` or `name: value` for a password, key or token. At the start of a line a
/// value of five characters is enough; inside prose it must be one run of eight or more with no
/// spaces, so a sentence that merely mentions a password is let through.
fn is_key_line(line: &str) -> bool {
    const QUOTES: [char; 3] = ['"', '\'', '`'];
    line.match_indices(['=', ':']).any(|(i, _)| {
        let before = line[..i].trim_end_matches(QUOTES).trim_end();
        let name = before
            .rsplit(|c: char| !is_name_char(c))
            .next()
            .unwrap_or("");
        if name.is_empty() || !KEY_NAMES.iter().any(|k| name.ends_with(k)) {
            return false;
        }
        let mut head = before
            .trim_start_matches(['-', '*', '>', '{', ',', ' ', '\t'])
            .trim_start_matches(QUOTES);
        for p in ["export ", "set ", "$env:"] {
            head = head.strip_prefix(p).unwrap_or(head).trim_start();
        }
        let value = line[i + 1..].trim().trim_matches(QUOTES).trim_matches(',');
        let value = value.trim_matches(QUOTES);
        if head == name {
            value.len() >= 5
        } else {
            value.len() >= 8 && !value.contains(char::is_whitespace)
        }
    })
}

/// Whether the text looks like a credential: a private key block (or the line that opens or
/// closes one, so a key cut into pieces is caught in each), a well-known token, a bearer string,
/// a login inside an address or a header, or a `name = value` line for a password, key or token.
pub fn looks_like_secret(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if (lower.contains("-----begin") || lower.contains("-----end")) && lower.contains("private key")
    {
        return true;
    }
    if PREFIXES.iter().any(|p| has_prefixed_token(&lower, p))
        || has_url_login(&lower)
        || has_bot_token(&lower)
        || has_jwt(&lower)
        || has_basic_login(&lower)
    {
        return true;
    }
    if lower.match_indices("bearer ").any(|(i, _)| {
        lower[i + 7..]
            .chars()
            .take_while(|c| is_token_char(*c))
            .count()
            >= 20
    }) {
        return true;
    }
    lower.lines().any(|l| is_key_line(l) || is_netrc_line(l))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_shapes_are_caught_and_plain_prose_passes() {
        let run = |n: usize| "a1B2".repeat(n);
        let rows: Vec<(String, bool)> = vec![
            ("Run `npm test` before pushing.".into(), false),
            ("The token budget is tracked in usage.md".into(), false),
            (
                "Ask about the task-management-system-rollout plan".into(),
                false,
            ),
            ("const tokenizer = new Tokenizer();".into(), false),
            ("Remember the secret: it is in the vault".into(), false),
            (format!("curl -H token={}", run(3)), true),
            ("see https://example.com/docs/path".into(), false),
            (format!("ghp_{}", run(5)), true),
            (format!("my key is sk-ant-{} ok", run(4)), true),
            (format!("export GITHUB_TOKEN={}", run(3)), true),
            (format!("//registry.example/:_authToken={}", run(3)), true),
            (format!("  \"api_key\": \"{}\",", run(3)), true),
            ("password: hunter2hunter2".into(), true),
            ("api_key=abc123456".into(), true),
            (format!("Authorization: Bearer {}", run(6)), true),
            ("https://user:hunter22@host.example/repo.git".into(), true),
            (format!("-----{} RSA PRIVATE KEY-----", "BEGIN"), true),
            (format!("-----{} OPENSSH PRIVATE KEY-----", "BEGIN"), true),
            (format!("-----{} RSA PRIVATE KEY-----", "END"), true),
            (format!("-----{} CERTIFICATE-----", "BEGIN"), false),
            (format!("bot123456789:AA{}", run(9)), true),
            (
                format!("https://api.telegram.org/bot123456789:AA{}/getMe", run(9)),
                true,
            ),
            ("The ratio is 12:30:45 or 123456789 to 5".into(), false),
            (format!("SECRET_KEY={}", run(3)), true),
            (format!("STRIPE_SECRET_KEY: {}", run(3)), true),
            (format!("DB_PASS={}", run(2)), true),
            ("DB_PWD=hunter22".into(), true),
            (format!("sk_live_{}", run(5)), true),
            (format!("rk_live_{}", run(5)), true),
            (format!("hf_{}", run(5)), true),
            (format!("npm_{}", run(5)), true),
            (format!("ya29.{}", run(5)), true),
            (format!("GOCSPX-{}", run(5)), true),
            (format!("xoxe-{}", run(5)), true),
            (format!("eyJ{}.eyJ{}.{}", run(4), run(4), run(6)), true),
            (format!("Authorization: Basic {}", run(6)), true),
            (
                "The basic configuration of the router is done".into(),
                false,
            ),
            (format!("Cookie: session={}", run(4)), true),
            (
                "machine example.org login pat password hunter22".into(),
                true,
            ),
            ("Reset the password manager on Monday".into(), false),
            ("the login page asks for your password first".into(), false),
            ("The session: planning for the quarter".into(), false),
        ];
        for (text, secret) in rows {
            assert_eq!(looks_like_secret(&text), secret, "{text}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn only_plain_local_files_clear_of_credential_stores_may_leave() {
        use std::path::Path;
        // The places themselves, by name: any spelling Windows opens as the same file matches.
        for (path, secret) in [
            (r"C:\Users\a\.claude\.credentials.json", true),
            (r"C:\Users\a\.claude\.credentials.json.", true),
            (r"C:\Users\a\.claude\.credentials.json ", true),
            (r"C:\Users\a\.claude\.credentials.json::$DATA", true),
            (r"C:\Users\a\.git-credentials", true),
            (r"C:\Users\a\AppData\Roaming\GitHub CLI\hosts.yml", true),
            (r"C:\Users\a\.config\gh\hosts.yml", true),
            (
                r"C:\Users\a\AppData\Local\Google\Chrome\User Data\Default\Login Data",
                true,
            ),
            (
                r"C:\Users\a\AppData\Local\Google\Chrome\User Data\Default\Network\Cookies",
                true,
            ),
            (
                r"C:\Users\a\AppData\Roaming\Mozilla\Firefox\Profiles\x\logins.json",
                true,
            ),
            (
                r"C:\Users\a\AppData\Roaming\Mozilla\Firefox\Profiles\x\key4.db",
                true,
            ),
            (r"C:\Users\a\.ssh.\id_ed25519", true),
            (r"C:\Users\a\vault.kdbx", true),
            (r"C:\Users\a\Pictures\cat.png", false),
            (r"C:\Users\a\site\hosts.yml", false),
            (r"C:\Users\a\notes\cookies.md", false),
            (r"C:\Users\a\notes\credentials-howto.md", false),
        ] {
            assert_eq!(secret_path(Path::new(path)), secret, "{path}");
        }

        // Only a plain local drive path passes, before anything touches the disk.
        for path in [
            r"\\server\share\cat.png",
            "//server/share/cat.png",
            r"\\?\C:\Users\a\cat.png",
            r"\\?\UNC\server\share\cat.png",
            r"\\.\C:\Users\a\cat.png",
            r"C:\Users\a\cat.png:hidden",
            r"C:\Users\a\cat.png.",
            r"C:\Users\a\cat.png ",
            r"C:\Users\a\..\b\cat.png",
            "cat.png",
            r"C:cat.png",
        ] {
            assert!(
                matches!(
                    admit_outbound_file(Path::new(path)),
                    Err(OutboundRefusal::NotPlain(_))
                ),
                "{path}: {:?}",
                admit_outbound_file(Path::new(path))
            );
        }

        // On disk: a plain file passes and comes back resolved; a secret is refused as written,
        // and also when only the resolved path shows it (a junction into a key folder).
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("cat.png");
        std::fs::write(&plain, b"png").unwrap();
        let got = admit_outbound_file(&plain).unwrap();
        assert_eq!(std::fs::read(&got).unwrap(), b"png");
        assert!(!got.to_string_lossy().starts_with(r"\\"), "{got:?}");
        assert_eq!(
            admit_outbound_file(&dir.path().join("gone.png")),
            Err(OutboundRefusal::Missing)
        );
        let keys = dir.path().join(".aws");
        std::fs::create_dir(&keys).unwrap();
        std::fs::write(keys.join("config.txt"), b"key").unwrap();
        assert_eq!(
            admit_outbound_file(&keys.join("config.txt")),
            Err(OutboundRefusal::Secret)
        );
        let alias = dir.path().join("photos");
        let out = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&alias)
            .arg(&keys)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "mklink /J needs no privilege: {out:?}"
        );
        assert!(!secret_path(&alias.join("config.txt")));
        assert_eq!(
            admit_outbound_file(&alias.join("config.txt")),
            Err(OutboundRefusal::Secret)
        );
    }
}
