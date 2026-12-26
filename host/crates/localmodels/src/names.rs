//! The short name a local model goes by in the picker and on a chat's chip, when the user has not
//! given it one: the family and the version, without the size, the quantisation, "instruct" or
//! tags ("qwen3.8-flash-next-iq3_s" reads "Qwen 3.8"). A model with no version keeps its size
//! ("gpt-oss-20b" reads "Gpt 20B"), and a size comes back as the first tell-apart word when two
//! models share a family and version. Pure, so a table test covers it.

/// Words that say nothing about which model it is.
const NOISE: &[&str] = &["instruct", "chat", "latest", "gguf", "it", "text"];

/// A quantisation or file-format token: `q4_k_m`, `iq3_s`, `fp16`, `bf16`, `int8`, `awq`...
fn is_quant(t: &str) -> bool {
    let head = t.split('_').next().unwrap_or(t);
    let digits_after = |prefix: &str| {
        head.strip_prefix(prefix)
            .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
    };
    ["q", "iq", "fp", "bf", "f", "int"]
        .iter()
        .any(|p| digits_after(p))
        || matches!(head, "awq" | "gptq" | "gguf" | "mlx")
}

/// `7b`, `32b`, `0.6b`, `270m`: a parameter count.
fn size_of(t: &str) -> Option<String> {
    let (num, unit) = t.split_at(t.len().checked_sub(1)?);
    let ok = matches!(unit, "b" | "m")
        && !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && num.bytes().next().is_some_and(|b| b.is_ascii_digit());
    ok.then(|| format!("{num}{}", unit.to_ascii_uppercase()))
}

fn is_version(t: &str) -> bool {
    !t.is_empty()
        && t.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && t.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && !t.ends_with('.')
}

fn capitalised(w: &str) -> String {
    let mut c = w.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// A model's name split into what it is called (`base`) and the words that tell it from its
/// siblings (`extras`, in order).
struct Parts {
    base: String,
    extras: Vec<String>,
    /// The family in lower case (`qwen`), the version as written (`3.8`) and the parameter count
    /// in billions, where the name gives them.
    family: String,
    version: Option<String>,
    billions: Option<f64>,
}

fn parts(model: &str) -> Parts {
    // The last path segment: `hf.co/org/name:tag` is `name:tag`.
    let name = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    let name = name.strip_suffix(".gguf").unwrap_or(&name);
    let mut tokens: Vec<String> = name
        .split(['-', ':', ' ', '@'])
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect();
    // `qwen3.8` is the family `qwen` and the version `3.8`.
    let (mut family, mut version) = (String::new(), None);
    if let Some(first) = tokens.first().cloned() {
        let at = first
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(first.len());
        let (letters, rest) = first.split_at(at);
        if !letters.is_empty() {
            family = letters.trim_end_matches(['.', '_']).to_owned();
            if is_version(rest) {
                version = Some(rest.to_owned());
            } else if !rest.is_empty() {
                // `qwen3_5` or `phi4mini`: keep the whole token as written.
                family = first;
            }
            tokens.remove(0);
        }
    }
    // `gpt-oss-20b` has no version in its first word; `llama-3.2-3b` has one in its second.
    if version.is_none() && tokens.first().is_some_and(|t| is_version(t)) {
        version = Some(tokens.remove(0));
    }
    let mut size = None;
    let mut extras = Vec::new();
    let mut in_quant = false;
    for t in tokens {
        if is_quant(&t) {
            in_quant = true;
            continue;
        }
        // The `k` and `m` of `q4-k-m` when a quantisation is written with dashes, and filler.
        if (in_quant && t.len() <= 2) || NOISE.contains(&t.as_str()) {
            continue;
        }
        if size.is_none() && size_of(&t).is_some() {
            size = size_of(&t);
            continue;
        }
        in_quant = false;
        extras.push(capitalised(&t));
    }
    let billions = size.as_deref().and_then(|s| {
        let (num, unit) = s.split_at(s.len() - 1);
        let n: f64 = num.parse().ok()?;
        Some(if unit == "M" { n / 1000.0 } else { n })
    });
    let found = (family.clone(), version.clone());
    let mut base: Vec<String> = Vec::new();
    if !family.is_empty() {
        base.push(capitalised(&family));
    }
    // With a version the name is short ("Qwen 4"); the size only tells two apart.
    if version.is_some() {
        base.extend(version);
        extras.splice(0..0, size);
    } else {
        base.extend(size);
    }
    if base.is_empty() {
        // Nothing to go on: the name as the server gives it.
        return Parts {
            base: model.to_owned(),
            extras: Vec::new(),
            family: String::new(),
            version: None,
            billions: None,
        };
    }
    Parts {
        base: base.join(" "),
        extras,
        family: found.0,
        version: found.1,
        billions,
    }
}

/// The default short name of one model.
pub fn default_alias(model: &str) -> String {
    parts(model).base
}

/// Which of `there` stands in for `gone`: the newest version of the same family, and of two alike
/// the first. `None` when the family is not there.
pub fn successor<'a>(gone: &str, there: &[&'a str]) -> Option<&'a str> {
    let family = parts(gone).family;
    let version = |m: &str| -> Vec<u32> {
        let v = parts(m).version.unwrap_or_default();
        v.split('.').filter_map(|n| n.parse().ok()).collect()
    };
    there
        .iter()
        .rev()
        .filter(|m| !family.is_empty() && parts(m).family == family)
        .max_by_key(|m| version(m))
        .copied()
}

/// The default short names of several models listed together. Names that come out the same each
/// take their model's next distinguishing word, until they differ or the words run out.
pub fn default_aliases(models: &[&str]) -> Vec<String> {
    let all: Vec<Parts> = models.iter().map(|m| parts(m)).collect();
    let mut used = vec![0usize; all.len()];
    let name = |i: usize, used: &[usize]| {
        std::iter::once(all[i].base.as_str())
            .chain(all[i].extras.iter().take(used[i]).map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    };
    loop {
        let names: Vec<String> = (0..all.len()).map(|i| name(i, &used)).collect();
        let mut grew = false;
        for i in 0..all.len() {
            let clashes = names
                .iter()
                .enumerate()
                .any(|(j, n)| j != i && *n == names[i] && models[j] != models[i]);
            if clashes && used[i] < all[i].extras.len() {
                used[i] += 1;
                grew = true;
            }
        }
        if !grew {
            return names;
        }
    }
}

/// The smallest model, in billions of parameters, the coding line is shipped for: a small model of
/// the same family is not the one to hand a long coding task.
const CODING_MIN_BILLIONS: f64 = 14.0;

/// What a well-known model is best for, in a line: the picker's subtitle until the user writes
/// their own. A line is shipped only for the models it was written for (Qwen 4 and newer at a
/// size that suits long coding work), so several models of one family do not all repeat
/// it. `None` otherwise; the picker then shows a plain fact ("Runs on this PC") and Settings says
/// a line is missing.
pub fn default_best_for(model: &str) -> Option<&'static str> {
    let p = parts(model);
    let major = p
        .version
        .as_deref()
        .and_then(|v| v.split('.').next())
        .and_then(|m| m.parse::<u32>().ok());
    match p.family.as_str() {
        "qwen"
            if major.is_some_and(|m| m >= 4)
                && p.billions.is_none_or(|b| b >= CODING_MIN_BILLIONS) =>
        {
            Some("Best for coding and long-running tasks")
        }
        _ => None,
    }
}

/// The line a local model shows when nobody wrote one and none is shipped for its family.
pub const FALLBACK_BEST_FOR: &str = "Runs on this PC";

#[cfg(test)]
mod tests {
    use super::successor;

    #[test]
    fn a_model_that_went_is_followed_by_the_newest_of_its_family() {
        let there = ["llama-3.2-3b", "qwen3.8-flash", "qwen4-35b-q4", "qwen4-8b"];
        for (gone, want) in [
            ("qwen3.5:4b", Some("qwen4-35b-q4")),
            ("hf.co/org/Llama-3.1-8B-Instruct", Some("llama-3.2-3b")),
            ("mistral-7b", None),
        ] {
            assert_eq!(successor(gone, &there), want, "{gone}");
        }
        assert_eq!(successor("qwen3", &[]), None);
    }
}
