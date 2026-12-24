//! Workflows: the built-in Ming-Image graph and ComfyUI API exports the user adds, and filling
//! their placeholders for one picture.
//!
//! A workflow is ComfyUI's API format: an object of nodes, each `{class_type, inputs}`. Where a
//! value should come from the call it holds a placeholder:
//!
//! | placeholder | becomes |
//! |---|---|
//! | `{{prompt}}`, `{{negative}}` | the text (also inside a longer string) |
//! | `{{width}}`, `{{height}}`, `{{seed}}`, `{{steps}}` | a number |
//! | `{{prefix}}` | the file name prefix for ComfyUI's save node |
//! | `{{image}}` | the picture a round starts from, as ComfyUI's input folder names it (a Load Image node's `image`) |
//! | `{{denoise}}` | how far the pictures move away from that picture, from 0 to 1 (a number) |
//!
//! An edit workflow is one that starts from a picture: it has an `{{image}}` placeholder, usually
//! feeding a Load Image node whose picture is encoded into the starting latent, and a `{{denoise}}`
//! on its scheduler or sampler. A number or picture placeholder is replaced only when it is the
//! whole string, since ComfyUI wants a number (or a file name) there. Any other `{{name}}` is left as it is. The fill works on parsed JSON, never on
//! raw text, so quotes and new lines in a prompt cannot change the graph's shape.

use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::path::Path;

/// The built-in Ming-Image 0.2 graph. Model files are named as ComfyUI's own model folders hold
/// them; ComfyUI finds them itself, so no path on this PC is written here.
const MING: &str = include_str!("ming.json");
/// The same graph starting from a picture: the picture is loaded, scaled to the picture size and
/// encoded with Ming's own VAE into the starting latent, and the scheduler's denoise says how
/// much of it is redrawn.
const MING_EDIT: &str = include_str!("ming_edit.json");

/// The largest workflow file Helm reads.
pub const MAX_WORKFLOW_BYTES: u64 = 512 * 1024;

/// What one picture fills in.
#[derive(Clone, Debug)]
pub struct Fill<'a> {
    pub prompt: &'a str,
    pub negative: &'a str,
    pub width: u32,
    pub height: u32,
    pub seed: u64,
    pub steps: u32,
    pub prefix: &'a str,
    /// The uploaded picture an edit workflow starts from; empty for a plain one.
    pub image: &'a str,
    pub denoise: f64,
}

pub fn builtin() -> Value {
    serde_json::from_str(MING).expect("the built-in workflow is valid JSON")
}

/// The built-in Ming-Image graph that starts from a picture.
pub fn builtin_edit() -> Value {
    serde_json::from_str(MING_EDIT).expect("the built-in edit workflow is valid JSON")
}

/// Read and check an edit workflow file: a workflow with an `{{image}}` placeholder too, so the
/// picture has somewhere to go.
pub fn read_edit_file(path: &str) -> Result<Value, String> {
    let v = read_file(path)?;
    if !mentions(&v, "image") {
        return Err(format!(
            "The edit workflow {path} cannot be used: it has no {{{{image}}}} placeholder, so the picture it starts from would go nowhere."
        ));
    }
    Ok(v)
}

/// Check a workflow's shape: an object of nodes that each name a `class_type`, with a
/// `{{prompt}}` somewhere.
pub fn parse(text: &str) -> Result<Value, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let v: Value =
        serde_json::from_str(text).map_err(|e| format!("it is not valid JSON ({e})."))?;
    let nodes = v
        .as_object()
        .ok_or("it is not a ComfyUI API workflow: save it from ComfyUI with \"Export (API)\".")?;
    if nodes.is_empty() {
        return Err("it has no nodes.".to_owned());
    }
    if let Some(id) = nodes
        .iter()
        .find(|(_, n)| !n.get("class_type").is_some_and(Value::is_string))
        .map(|(id, _)| id)
    {
        return Err(format!(
            "node {id} has no class_type: save the workflow from ComfyUI with \"Export (API)\"."
        ));
    }
    if !mentions(&v, "prompt") {
        return Err("it has no {{prompt}} placeholder, so the prompt would go nowhere.".to_owned());
    }
    Ok(v)
}

/// Read and check a workflow file. The error names the file and the reason.
pub fn read_file(path: &str) -> Result<Value, String> {
    let fail = |why: String| format!("The workflow {path} cannot be used: {why}");
    let p = helm_platform::pathgate::check(path).map_err(|r| fail(r.to_string()))?;
    let meta = std::fs::metadata(&p).map_err(|e| fail(format!("{e}.")))?;
    if !meta.is_file() {
        return Err(fail("it is not a file.".to_owned()));
    }
    if meta.len() > MAX_WORKFLOW_BYTES {
        return Err(fail(format!(
            "it is larger than {} KB.",
            MAX_WORKFLOW_BYTES / 1024
        )));
    }
    let text = std::fs::read_to_string(Path::new(&p)).map_err(|e| fail(format!("{e}.")))?;
    parse(&text).map_err(fail)
}

/// Whether a `{{name}}` placeholder appears anywhere in the graph.
pub fn mentions(v: &Value, name: &str) -> bool {
    let tag = format!("{{{{{name}}}}}");
    match v {
        Value::String(s) => s.contains(&tag),
        Value::Array(a) => a.iter().any(|x| mentions(x, name)),
        Value::Object(o) => o.values().any(|x| mentions(x, name)),
        _ => false,
    }
}

/// The distinct node classes of a graph, for checking that ComfyUI has them all.
pub fn class_types(v: &Value) -> BTreeSet<String> {
    v.as_object()
        .map(|o| {
            o.values()
                .filter_map(|n| n.get("class_type").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The graph with every known placeholder filled for one picture.
pub fn fill(graph: &Value, f: &Fill) -> Value {
    match graph {
        Value::String(s) => fill_str(s, f),
        Value::Array(a) => Value::Array(a.iter().map(|x| fill(x, f)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), fill(x, f)))
                .collect::<Map<String, Value>>(),
        ),
        other => other.clone(),
    }
}

fn fill_str(s: &str, f: &Fill) -> Value {
    match s {
        "{{width}}" => return Value::from(f.width),
        "{{height}}" => return Value::from(f.height),
        "{{seed}}" => return Value::from(f.seed),
        "{{steps}}" => return Value::from(f.steps),
        "{{prefix}}" => return Value::from(f.prefix),
        "{{image}}" => return Value::from(f.image),
        "{{denoise}}" => return Value::from(f.denoise),
        _ => {}
    }
    if !s.contains("{{") {
        return Value::String(s.to_owned());
    }
    // One pass: text that came in is never searched for placeholders again.
    let parts: Vec<String> = s
        .split("{{prompt}}")
        .map(|p| p.replace("{{negative}}", f.negative))
        .collect();
    Value::String(parts.join(f.prompt))
}
