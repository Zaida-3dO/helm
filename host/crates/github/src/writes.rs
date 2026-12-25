//! Checked writes: a top-level comment, a single review comment, a reply, resolve or unresolve, a
//! review or a merge at the head the page showed, and the draft state. Each takes typed fields only, reads GitHub first, builds
//! GitHub's input from that read, and sends its write once. A refusal before the write sends
//! nothing; see `client` for how the write's own outcome is classed.
//!
//! Helm does not continue a review the user started on GitHub: while one is in progress, a single
//! comment, a reply or a new review is refused with `[ReviewPending]`, since GitHub would otherwise
//! file it into that unseen review.

use crate::client::{Answer, Client};
use crate::error::{Class, GhError, GhResult};
use crate::graphql::{self, is_node_id, is_repo_path, json_len, MAX_BODY_BYTES};
use crate::rest::{is_full_sha, is_name};
use crate::transport::{Method, Request};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommentArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub body: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewCommentArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub head: String,
    pub path: String,
    pub line: u64,
    pub side: String,
    #[serde(default)]
    pub start_line: Option<u64>,
    pub body: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplyArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub thread_id: String,
    pub body: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolveArgs {
    pub thread_id: String,
    pub resolve: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub head: String,
    pub event: String,
    pub body: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub head: String,
    pub method: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DraftArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub draft: bool,
}

const MAX_LINE: u64 = 10_000_000;

pub fn check_pr(owner: &str, repo: &str, number: u64) -> GhResult<()> {
    if !is_name(owner) || !is_name(repo) {
        return Err(GhError::invalid("owner and repo must be GitHub names."));
    }
    if number == 0 || number > i32::MAX as u64 {
        return Err(GhError::invalid("number must be a pull request number."));
    }
    Ok(())
}

fn check_body(body: &str, required: bool) -> GhResult<()> {
    if required && body.trim().is_empty() {
        return Err(GhError::invalid("Write something first."));
    }
    if json_len(body) > MAX_BODY_BYTES {
        return Err(GhError::new(
            Class::TooLarge,
            "That text is over GitHub's 60,000-byte limit.",
        ));
    }
    Ok(())
}

fn check_node(id: &str) -> GhResult<()> {
    if is_node_id(id) {
        Ok(())
    } else {
        Err(GhError::invalid("That is not a GitHub thread id."))
    }
}

/// What a write needs to know about the pull request, read just before it.
#[derive(Debug)]
struct PrFacts {
    id: String,
    open: bool,
    draft: bool,
    head: String,
    pending: bool,
}

fn graphql_request(id: &str, variables: Value) -> GhResult<Request> {
    let doc = graphql::doc(id).expect("compiled document");
    Ok(Request {
        method: Method::Post,
        endpoint: "graphql".into(),
        body: Some(graphql::body(doc, Some(&variables))?),
    })
}

fn not_sent(a: &Answer) -> GhError {
    GhError::new(
        Class::Refused,
        format!("GitHub answered {}; nothing was sent.", a.status),
    )
}

fn read_pr(c: &Client, owner: &str, repo: &str, number: u64) -> GhResult<PrFacts> {
    let req = graphql_request(
        "pullRequestForWrite",
        json!({"owner": owner, "repo": repo, "number": number}),
    )?;
    let a = c.read(&req)?;
    if a.status != 200 {
        return Err(not_sent(&a));
    }
    let pr = &a.data["repository"]["pullRequest"];
    let (Some(id), Some(state), Some(head)) = (
        pr["id"].as_str(),
        pr["state"].as_str(),
        pr["headRefOid"].as_str(),
    ) else {
        return Err(GhError::new(
            Class::Refused,
            format!(
                "{owner}/{repo}#{number} is not a pull request Helm can see; nothing was sent."
            ),
        ));
    };
    Ok(PrFacts {
        id: id.to_owned(),
        draft: pr["isDraft"] == Value::Bool(true),
        open: state == "OPEN" && pr["merged"] != Value::Bool(true),
        head: head.to_owned(),
        pending: pr["pending"]["totalCount"].as_u64().unwrap_or(0) > 0,
    })
}

fn review_pending() -> GhError {
    GhError::new(
        Class::ReviewPending,
        "You have a review in progress on GitHub. Finish or discard it there first; nothing was sent.",
    )
}

fn closed() -> GhError {
    GhError::new(
        Class::Closed,
        "The pull request is closed; nothing was sent.",
    )
}

fn head_moved() -> GhError {
    GhError::new(
        Class::HeadMoved,
        "The pull request has new commits since this view was loaded. Refresh to see the latest changes; nothing was sent.",
    )
}

fn rest_post(endpoint: String, body: Value) -> Request {
    Request {
        method: Method::Post,
        endpoint,
        body: Some(body),
    }
}

/// One top-level conversation comment. Allowed on closed and merged pull requests, as on GitHub.
pub fn comment(c: &Client, a: &CommentArgs) -> GhResult<Answer> {
    check_pr(&a.owner, &a.repo, a.number)?;
    check_body(&a.body, true)?;
    read_pr(c, &a.owner, &a.repo, a.number)?;
    c.write(&rest_post(
        format!("repos/{}/{}/issues/{}/comments", a.owner, a.repo, a.number),
        json!({"body": a.body}),
    ))
}

/// One published line or range comment on the head the page showed.
pub fn review_comment(c: &Client, a: &ReviewCommentArgs) -> GhResult<Answer> {
    check_pr(&a.owner, &a.repo, a.number)?;
    if !is_full_sha(&a.head) {
        return Err(GhError::invalid("head must be a full commit sha."));
    }
    if !is_repo_path(&a.path) {
        return Err(GhError::invalid("path must be a file in the repository."));
    }
    if !matches!(a.side.as_str(), "LEFT" | "RIGHT") {
        return Err(GhError::invalid("side must be LEFT or RIGHT."));
    }
    if a.line == 0 || a.line > MAX_LINE || a.start_line.is_some_and(|s| s == 0 || s >= a.line) {
        return Err(GhError::invalid(
            "line must be a line number, after startLine when one is given.",
        ));
    }
    check_body(&a.body, true)?;
    let pr = read_pr(c, &a.owner, &a.repo, a.number)?;
    if pr.head != a.head {
        return Err(head_moved());
    }
    if pr.pending {
        return Err(review_pending());
    }
    let mut body = json!({
        "body": a.body,
        "commit_id": a.head,
        "path": a.path,
        "line": a.line,
        "side": a.side,
    });
    if let Some(s) = a.start_line {
        body["start_line"] = json!(s);
        body["start_side"] = json!(a.side);
    }
    c.write(&rest_post(
        format!("repos/{}/{}/pulls/{}/comments", a.owner, a.repo, a.number),
        body,
    ))
}

/// The thread as GitHub has it: whether it is resolved and which pull request it is on.
struct ThreadFacts {
    resolved: bool,
    owner: String,
    repo: String,
    number: u64,
}

fn read_thread(c: &Client, thread_id: &str) -> GhResult<ThreadFacts> {
    let a = c.read(&graphql_request(
        "reviewThreadForWrite",
        json!({"threadId": thread_id}),
    )?)?;
    if a.status != 200 {
        return Err(not_sent(&a));
    }
    let n = &a.data["node"];
    let pr = &n["pullRequest"];
    match (
        n["__typename"].as_str(),
        n["isResolved"].as_bool(),
        pr["number"].as_u64(),
        pr["repository"]["owner"]["login"].as_str(),
        pr["repository"]["name"].as_str(),
    ) {
        (Some("PullRequestReviewThread"), Some(resolved), Some(number), Some(o), Some(r)) => {
            Ok(ThreadFacts {
                resolved,
                owner: o.to_owned(),
                repo: r.to_owned(),
                number,
            })
        }
        _ => Err(GhError::new(
            Class::Refused,
            "GitHub has no such review thread; nothing was sent.",
        )),
    }
}

/// A reply in an existing thread, posted at once.
pub fn review_reply(c: &Client, a: &ReplyArgs) -> GhResult<Answer> {
    check_pr(&a.owner, &a.repo, a.number)?;
    check_node(&a.thread_id)?;
    check_body(&a.body, true)?;
    let t = read_thread(c, &a.thread_id)?;
    if t.number != a.number
        || !t.owner.eq_ignore_ascii_case(&a.owner)
        || !t.repo.eq_ignore_ascii_case(&a.repo)
    {
        return Err(GhError::new(
            Class::Refused,
            "That thread is not on this pull request; nothing was sent.",
        ));
    }
    if read_pr(c, &a.owner, &a.repo, a.number)?.pending {
        return Err(review_pending());
    }
    c.mutate(
        &graphql_request(
            "addPullRequestReviewThreadReply",
            json!({"threadId": a.thread_id, "body": a.body}),
        )?,
        "addPullRequestReviewThreadReply",
    )
}

/// Resolve or unresolve one thread. Already in that state: answered from the read, no write
/// (`data.changed` is false).
pub fn review_resolve(c: &Client, a: &ResolveArgs) -> GhResult<Answer> {
    check_node(&a.thread_id)?;
    let t = read_thread(c, &a.thread_id)?;
    if t.resolved == a.resolve {
        return Ok(Answer {
            status: 200,
            rate_limit: None,
            next_page: None,
            data: json!({"thread": {"id": a.thread_id, "isResolved": t.resolved}, "changed": false}),
            errors: None,
        });
    }
    let id = if a.resolve {
        "resolveReviewThread"
    } else {
        "unresolveReviewThread"
    };
    let mut ans = c.mutate(&graphql_request(id, json!({"threadId": a.thread_id}))?, id)?;
    if let Value::Object(m) = &mut ans.data {
        m.insert("changed".into(), Value::Bool(true));
    }
    Ok(ans)
}

/// A new review at `head`, submitted at once: Comment, Approve or Request changes.
pub fn review(c: &Client, a: &ReviewArgs) -> GhResult<Answer> {
    check_pr(&a.owner, &a.repo, a.number)?;
    if !is_full_sha(&a.head) {
        return Err(GhError::invalid("head must be a full commit sha."));
    }
    let needs_text = match a.event.as_str() {
        "APPROVE" => false,
        "COMMENT" | "REQUEST_CHANGES" => true,
        _ => {
            return Err(GhError::invalid(
                "event must be COMMENT, APPROVE or REQUEST_CHANGES.",
            ))
        }
    };
    check_body(&a.body, needs_text)?;
    let pr = read_pr(c, &a.owner, &a.repo, a.number)?;
    if !pr.open {
        return Err(closed());
    }
    if pr.head != a.head {
        return Err(head_moved());
    }
    if pr.pending {
        return Err(review_pending());
    }
    c.write(&rest_post(
        format!("repos/{}/{}/pulls/{}/reviews", a.owner, a.repo, a.number),
        json!({"commit_id": a.head, "body": a.body, "event": a.event}),
    ))
}

// ---- merging, and the draft state ---------------------------------------------------------

/// Merge at `head`, the commit the page showed. GitHub is given that commit too, so one pushed
/// between the read and the merge refuses it.
pub fn merge(c: &Client, a: &MergeArgs) -> GhResult<Answer> {
    check_pr(&a.owner, &a.repo, a.number)?;
    if !is_full_sha(&a.head) {
        return Err(GhError::invalid("head must be a full commit sha."));
    }
    if !graphql::MERGE_METHODS.contains(&a.method.as_str()) {
        return Err(GhError::invalid("method must be MERGE, SQUASH or REBASE."));
    }
    let pr = read_pr(c, &a.owner, &a.repo, a.number)?;
    if !pr.open {
        return Err(closed());
    }
    if pr.head != a.head {
        return Err(head_moved());
    }
    if pr.draft {
        return Err(GhError::new(
            Class::Refused,
            "It is still a draft: mark it ready for review first. Nothing was sent.",
        ));
    }
    c.mutate(
        &graphql_request(
            "mergePullRequest",
            json!({"pullRequestId": pr.id, "head": a.head, "method": a.method}),
        )?,
        "mergePullRequest",
    )
}

/// Mark a draft ready for review, or an open pull request a draft. Already so: answered from the
/// read, no write.
pub fn draft(c: &Client, a: &DraftArgs) -> GhResult<Answer> {
    check_pr(&a.owner, &a.repo, a.number)?;
    let pr = read_pr(c, &a.owner, &a.repo, a.number)?;
    if !pr.open {
        return Err(closed());
    }
    if pr.draft == a.draft {
        return Ok(Answer {
            status: 200,
            rate_limit: None,
            next_page: None,
            data: json!({"pullRequest": {"isDraft": pr.draft}}),
            errors: None,
        });
    }
    let id = if a.draft {
        "convertPullRequestToDraft"
    } else {
        "markPullRequestReadyForReview"
    };
    c.mutate(&graphql_request(id, json!({"pullRequestId": pr.id}))?, id)
}

// ---- your own comments, and reactions -----------------------------------------------------

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommentEditArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub comment_id: String,
    pub body: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommentDeleteArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub comment_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReactArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub comment_id: String,
    pub content: String,
}

/// A comment as GitHub has it: where it lives, whether the signed-in user wrote it, and the
/// reactions on it.
struct CommentFacts {
    /// A conversation comment (otherwise a line comment in a review).
    issue: bool,
    mine: bool,
    owner: String,
    repo: String,
    number: u64,
    reactions: Value,
}

fn read_comment(c: &Client, comment_id: &str) -> GhResult<CommentFacts> {
    check_node(comment_id).map_err(|_| GhError::invalid("That is not a GitHub comment id."))?;
    let a = c.read(&graphql_request(
        "commentForWrite",
        json!({"commentId": comment_id}),
    )?)?;
    if a.status != 200 {
        return Err(not_sent(&a));
    }
    let n = &a.data["node"];
    let issue = match n["__typename"].as_str() {
        Some("IssueComment") => true,
        Some("PullRequestReviewComment") => false,
        _ => {
            return Err(GhError::new(
                Class::Refused,
                "GitHub has no such comment; nothing was sent.",
            ))
        }
    };
    let parent = if issue {
        &n["issue"]
    } else {
        &n["pullRequest"]
    };
    match (
        parent["number"].as_u64(),
        parent["repository"]["owner"]["login"].as_str(),
        parent["repository"]["name"].as_str(),
    ) {
        (Some(number), Some(o), Some(r)) => Ok(CommentFacts {
            issue,
            mine: n["viewerDidAuthor"].as_bool() == Some(true),
            owner: o.to_owned(),
            repo: r.to_owned(),
            number,
            reactions: n["reactionGroups"].clone(),
        }),
        _ => Err(GhError::new(
            Class::Refused,
            "GitHub has no such comment; nothing was sent.",
        )),
    }
}

/// The comment must be on the pull request the page shows.
fn on_this_pr(f: &CommentFacts, owner: &str, repo: &str, number: u64) -> GhResult<()> {
    if f.number == number
        && f.owner.eq_ignore_ascii_case(owner)
        && f.repo.eq_ignore_ascii_case(repo)
    {
        Ok(())
    } else {
        Err(GhError::new(
            Class::Refused,
            "That comment is not on this pull request; nothing was sent.",
        ))
    }
}

fn not_yours() -> GhError {
    GhError::new(
        Class::Refused,
        "You can only change comments you wrote; nothing was sent.",
    )
}

/// Edit one of your own comments, a conversation comment or a line comment.
pub fn comment_edit(c: &Client, a: &CommentEditArgs) -> GhResult<Answer> {
    check_pr(&a.owner, &a.repo, a.number)?;
    check_body(&a.body, true)?;
    let f = read_comment(c, &a.comment_id)?;
    on_this_pr(&f, &a.owner, &a.repo, a.number)?;
    if !f.mine {
        return Err(not_yours());
    }
    let id = if f.issue {
        "updateIssueComment"
    } else {
        "updatePullRequestReviewComment"
    };
    c.mutate(
        &graphql_request(id, json!({"commentId": a.comment_id, "body": a.body}))?,
        id,
    )
}

/// Delete one of your own comments.
pub fn comment_delete(c: &Client, a: &CommentDeleteArgs) -> GhResult<Answer> {
    check_pr(&a.owner, &a.repo, a.number)?;
    let f = read_comment(c, &a.comment_id)?;
    on_this_pr(&f, &a.owner, &a.repo, a.number)?;
    if !f.mine {
        return Err(not_yours());
    }
    let id = if f.issue {
        "deleteIssueComment"
    } else {
        "deletePullRequestReviewComment"
    };
    c.mutate(
        &graphql_request(id, json!({"commentId": a.comment_id}))?,
        id,
    )
}

/// Toggle your reaction on a comment: added when you have not reacted with it, removed when you
/// have. The answer is the comment's reactions as they stand after (`data.subject.reactionGroups`).
pub fn react(c: &Client, a: &ReactArgs) -> GhResult<Answer> {
    check_pr(&a.owner, &a.repo, a.number)?;
    if !graphql::REACTIONS.contains(&a.content.as_str()) {
        return Err(GhError::invalid("That is not a reaction GitHub offers."));
    }
    let f = read_comment(c, &a.comment_id)?;
    on_this_pr(&f, &a.owner, &a.repo, a.number)?;
    let have = f.reactions.as_array().is_some_and(|groups| {
        groups.iter().any(|g| {
            g["content"].as_str() == Some(a.content.as_str())
                && g["viewerHasReacted"].as_bool() == Some(true)
        })
    });
    let id = if have {
        "removeReaction"
    } else {
        "addReaction"
    };
    c.mutate(
        &graphql_request(id, json!({"commentId": a.comment_id, "content": a.content}))?,
        id,
    )
}
