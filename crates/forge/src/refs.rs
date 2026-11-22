//! Issue and pull request references in markdown and commit messages, found
//! the way the forges link them: `#12`, `owner/repo#12`, GitLab
//! `group/sub/project#12` and `!12` for merge requests, GitHub `GH-12`, and
//! issue or pull request URLs on the forge's own host. Each comes with its
//! byte range and whether a closing keyword (`Fixes #12`) precedes it.
//!
//! Pure: nothing here asks the forge. A GitHub or Forgejo `#12` may be an
//! issue or a pull request (they share numbers); [`crate::Forge::item_kind`]
//! tells which, and drops numbers that do not exist.
//!
//! Rules, and where they differ from the forges:
//! - Nothing inside a code span or a fenced code block (backticks or
//!   tildes) is a reference. Indented code blocks are not recognized: they
//!   need the surrounding block structure, and commit messages indent
//!   freely, where the forges do link.
//! - `#` and `!` need a word boundary before them: `C#1`, `a#1`, `&#123;`,
//!   `\#1` and `##1` are not references. A repository path before the sigil
//!   (`owner/repo#1`) must have a `/`, so GitLab's sibling-project
//!   shorthand `project#1` is not recognized either.
//! - The number is digits without a leading zero, ending at a word
//!   boundary: `#fff` and `#12ab` are not references, `#123` is, even when
//!   it was meant as a color (`color: #123`); the forges link it too.
//! - Any other URL is skipped whole, so a `#123` fragment in it is not a
//!   reference. A URL's range ends before trailing punctuation and at `)`
//!   or `]`; a URL in a link destination is reported like any other.
//! - Closing keywords are case-insensitive on every forge (GitLab's default
//!   pattern only allows either case on the first letter). The keyword is a
//!   whole word, optionally followed by `:`, then at least one space. On
//!   GitLab, `issue`/`issues` may stand between keyword and reference, and
//!   a list (`Closes #1, #2 and #3`, or just spaces between) closes every
//!   issue in it; GitHub and Forgejo need the keyword before each one. A
//!   reference known to be a pull request (`!12`, a `/pull/` URL) is never
//!   closing: keywords close issues only.

use std::ops::Range;

use crate::model::{ForgeKind, ItemKind, RepoRef};

/// What references are resolved against: the forge's kind, and the
/// repository the text belongs to (its host is the forge's host).
#[derive(Clone, Copy, Debug)]
pub struct RefContext<'a> {
    pub kind: ForgeKind,
    pub repo: &'a RepoRef,
}

/// One reference found in a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// Bytes of the text: `#12`, `owner/repo#12`, `GH-12`, `!12`, or the
    /// whole URL.
    pub range: Range<usize>,
    pub repo: RepoRef,
    pub number: u64,
    /// `Some` when the text tells: GitLab `#` (issue) and `!` (merge
    /// request), and a URL's path. `None` for a GitHub or Forgejo `#12`.
    pub kind: Option<ItemKind>,
    /// A closing keyword precedes it (`Fixes #12`).
    pub closing: bool,
}

/// The words that close an issue when a pull request with them merges (or
/// a commit with them lands on the default branch).
///
/// - GitHub: close, closes, closed, fix, fixes, fixed, resolve, resolves,
///   resolved.
/// - GitLab's default `issue_closing_pattern`: the same and their `-ing`
///   forms, and implement, implements, implemented, implementing.
/// - Forgejo's default `CLOSE_KEYWORDS`: GitHub's list.
#[must_use]
pub fn closing_keywords(kind: ForgeKind) -> &'static [&'static str] {
    const COMMON: &[&str] = &[
        "close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved",
    ];
    const GITLAB: &[&str] = &[
        "close",
        "closes",
        "closed",
        "closing",
        "fix",
        "fixes",
        "fixed",
        "fixing",
        "resolve",
        "resolves",
        "resolved",
        "resolving",
        "implement",
        "implements",
        "implemented",
        "implementing",
    ];
    match kind {
        ForgeKind::GitLab => GITLAB,
        ForgeKind::GitHub | ForgeKind::Forgejo => COMMON,
    }
}

/// Every reference in `text`, in order.
#[must_use]
pub fn references(text: &str, context: &RefContext<'_>) -> Vec<Reference> {
    let mut found = Vec::new();
    for segment in prose(text) {
        scan(text, segment, context, &mut found);
    }
    mark_closing(text, context.kind, &mut found);
    found
}

// ---- code ------------------------------------------------------------------

/// The parts of `text` outside code spans and fenced code blocks.
fn prose(text: &str) -> Vec<Range<usize>> {
    let mut code = Vec::new();
    // The fence's character, its length and where it opened.
    let mut fence: Option<(u8, usize, usize)> = None;
    let mut outside = 0;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        match fence {
            Some((mark, len, open)) => {
                if closes_fence(line, mark, len) {
                    code.push(open..offset);
                    fence = None;
                    outside = offset;
                }
            }
            None => {
                if let Some((mark, len)) = opens_fence(line) {
                    code_spans(text, outside..start, &mut code);
                    fence = Some((mark, len, start));
                }
            }
        }
    }
    match fence {
        Some((_, _, open)) => code.push(open..text.len()),
        None => code_spans(text, outside..text.len(), &mut code),
    }
    code.sort_by_key(|range| range.start);
    let mut parts = Vec::new();
    let mut at = 0;
    for range in code {
        if range.start > at {
            parts.push(at..range.start);
        }
        at = at.max(range.end);
    }
    if at < text.len() {
        parts.push(at..text.len());
    }
    parts
}

/// Up to three spaces of indentation, then the fence's run.
fn fence_run(line: &str) -> Option<(u8, usize, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let mark = *rest.as_bytes().first()?;
    if mark != b'`' && mark != b'~' {
        return None;
    }
    let len = rest.bytes().take_while(|&b| b == mark).count();
    Some((mark, len, &rest[len..]))
}

fn opens_fence(line: &str) -> Option<(u8, usize)> {
    let (mark, len, info) = fence_run(line)?;
    // A backtick fence's info string cannot hold a backtick.
    (len >= 3 && !(mark == b'`' && info.contains('`'))).then_some((mark, len))
}

fn closes_fence(line: &str, mark: u8, open: usize) -> bool {
    fence_run(line)
        .is_some_and(|(found, len, rest)| found == mark && len >= open && rest.trim().is_empty())
}

/// Code spans of `range`: a run of backticks up to the next run of the same
/// length, within one paragraph.
fn code_spans(text: &str, range: Range<usize>, code: &mut Vec<Range<usize>>) {
    let bytes = text.as_bytes();
    let run_at = |at: usize| {
        bytes[at..range.end]
            .iter()
            .take_while(|&&b| b == b'`')
            .count()
    };
    let mut i = range.start;
    while i < range.end {
        match bytes[i] {
            b'\\' => i += 2,
            b'`' => {
                let run = run_at(i);
                let mut j = i + run;
                let mut close = None;
                while j < range.end {
                    match bytes[j] {
                        b'`' => {
                            let found = run_at(j);
                            if found == run {
                                close = Some(j + found);
                                break;
                            }
                            j += found;
                        }
                        b'\n' if blank_line_follows(&text[j + 1..range.end]) => break,
                        _ => j += 1,
                    }
                }
                match close {
                    Some(end) => {
                        code.push(i..end);
                        i = end;
                    }
                    None => i += run,
                }
            }
            _ => i += 1,
        }
    }
}

fn blank_line_follows(rest: &str) -> bool {
    rest.split('\n')
        .next()
        .is_some_and(|line| line.trim().is_empty())
}

// ---- references --------------------------------------------------------------

fn scan(text: &str, segment: Range<usize>, context: &RefContext<'_>, found: &mut Vec<Reference>) {
    let bytes = text.as_bytes();
    let mut i = segment.start;
    while i < segment.end {
        if !bytes[i].is_ascii() {
            // Every sigil is ASCII; step over the whole character.
            i += text[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let rest = &text[i..segment.end];
        if is_url_start(rest) && word_boundary_before(text, i) {
            let end = i + url_len(rest);
            if let Some(reference) = url_reference(&text[i..end], i, context) {
                found.push(reference);
            }
            i = end;
            continue;
        }
        let short = match bytes[i] {
            b'#' => sigil_reference(text, &segment, i, context),
            b'!' if context.kind == ForgeKind::GitLab => {
                sigil_reference(text, &segment, i, context)
            }
            b'G' if context.kind == ForgeKind::GitHub && rest.starts_with("GH-") => {
                gh_reference(text, &segment, i, context)
            }
            _ => None,
        };
        match short {
            Some(reference) => {
                i = reference.range.end;
                found.push(reference);
            }
            None => i += 1,
        }
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_boundary_before(text: &str, at: usize) -> bool {
    text[..at]
        .chars()
        .next_back()
        .is_none_or(|c| !is_word_char(c))
}

/// Digits from `at` (no leading zero) ending at a word boundary within
/// `end`: the number and where it ends.
fn number_at(text: &str, at: usize, end: usize) -> Option<(u64, usize)> {
    let digits = text.as_bytes()[at..end]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits == 0 || text.as_bytes()[at] == b'0' {
        return None;
    }
    let stop = at + digits;
    if text[stop..].chars().next().is_some_and(is_word_char) {
        return None;
    }
    Some((text[at..stop].parse().ok()?, stop))
}

fn is_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'/')
}

/// `#12`, `owner/repo#12`, and on GitLab `!12` and `group/project!12`.
fn sigil_reference(
    text: &str,
    segment: &Range<usize>,
    at: usize,
    context: &RefContext<'_>,
) -> Option<Reference> {
    let sigil = text.as_bytes()[at];
    let (number, end) = number_at(text, at + 1, segment.end)?;
    let mut start = at;
    while start > segment.start && is_path_byte(text.as_bytes()[start - 1]) {
        start -= 1;
    }
    let repo = if start == at {
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| is_word_char(c) || matches!(c, '&' | '\\' | '#' | '!')) {
            return None;
        }
        context.repo.clone()
    } else {
        let before = text[..start].chars().next_back();
        if before.is_some_and(|c| is_word_char(c) || c == '@') {
            return None;
        }
        repo_from_path(&text[start..at], context)?
    };
    let kind = match (context.kind, sigil) {
        (ForgeKind::GitLab, b'!') => Some(ItemKind::PullRequest),
        (ForgeKind::GitLab, _) => Some(ItemKind::Issue),
        _ => None,
    };
    Some(Reference {
        range: start..end,
        repo,
        number,
        kind,
        closing: false,
    })
}

/// GitHub's `GH-12`.
fn gh_reference(
    text: &str,
    segment: &Range<usize>,
    at: usize,
    context: &RefContext<'_>,
) -> Option<Reference> {
    if !word_boundary_before(text, at) {
        return None;
    }
    let (number, end) = number_at(text, at + 3, segment.end)?;
    Some(Reference {
        range: at..end,
        repo: context.repo.clone(),
        number,
        kind: None,
        closing: false,
    })
}

/// `owner/repo` (GitHub, Forgejo) or `group/.../project` (GitLab).
fn repo_from_path(path: &str, context: &RefContext<'_>) -> Option<RepoRef> {
    let segments: Vec<&str> = path.split('/').collect();
    if segments
        .iter()
        .any(|segment| matches!(*segment, "" | "." | ".."))
    {
        return None;
    }
    let fits = match context.kind {
        ForgeKind::GitLab => segments.len() >= 2,
        ForgeKind::GitHub | ForgeKind::Forgejo => segments.len() == 2,
    };
    if !fits {
        return None;
    }
    let (owner, name) = path.rsplit_once('/')?;
    Some(RepoRef::new(context.repo.host.clone(), owner, name))
}

fn is_url_start(rest: &str) -> bool {
    ["https://", "http://"].iter().any(|scheme| {
        rest.get(..scheme.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
    })
}

/// A URL's length: up to whitespace, a quote, `<`, `>`, `)`, `]` or `|`,
/// less trailing punctuation (`.,:;!?*_~`, and any non-ASCII symbol such
/// as `…` or `”`).
fn url_len(rest: &str) -> usize {
    let end = rest
        .find(|c: char| {
            c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`' | ')' | ']' | '|')
        })
        .unwrap_or(rest.len());
    rest[..end]
        .trim_end_matches(|c: char| {
            matches!(c, '.' | ',' | ':' | ';' | '!' | '?' | '*' | '_' | '~')
                || (!c.is_ascii() && !c.is_alphanumeric())
        })
        .len()
}

/// An issue or pull request URL on the forge's host:
/// - GitHub: `/{owner}/{repo}/issues/{n}` and `/pull/{n}`;
/// - GitLab: `/{group/.../project}/-/issues/{n}`, `/-/work_items/{n}` and
///   `/-/merge_requests/{n}`;
/// - Forgejo: `/{owner}/{repo}/issues/{n}` and `/pulls/{n}`.
fn url_reference(url: &str, offset: usize, context: &RefContext<'_>) -> Option<Reference> {
    let (_, rest) = url.split_once("://")?;
    let (host, path) = rest.split_once('/')?;
    if !host.eq_ignore_ascii_case(&context.repo.host) {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let segments: Vec<&str> = path.split('/').collect();
    let (repo, kind, number) = match context.kind {
        ForgeKind::GitLab => {
            let dash = segments.iter().position(|segment| *segment == "-")?;
            let project = segments[..dash].join("/");
            let kind = match *segments.get(dash + 1)? {
                "issues" | "work_items" => ItemKind::Issue,
                "merge_requests" => ItemKind::PullRequest,
                _ => return None,
            };
            (
                repo_from_path(&project, context)?,
                kind,
                *segments.get(dash + 2)?,
            )
        }
        ForgeKind::GitHub | ForgeKind::Forgejo => {
            let [owner, name, section, number, ..] = segments.as_slice() else {
                return None;
            };
            let kind = match (context.kind, *section) {
                (_, "issues") => ItemKind::Issue,
                (ForgeKind::GitHub, "pull") | (ForgeKind::Forgejo, "pulls") => {
                    ItemKind::PullRequest
                }
                _ => return None,
            };
            (
                repo_from_path(&format!("{owner}/{name}"), context)?,
                kind,
                *number,
            )
        }
    };
    if number.is_empty() || number.starts_with('0') || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(Reference {
        range: offset..offset + url.len(),
        repo,
        number: number.parse().ok()?,
        kind: Some(kind),
        closing: false,
    })
}

// ---- closing keywords ----------------------------------------------------------

fn mark_closing(text: &str, kind: ForgeKind, found: &mut [Reference]) {
    // The end of the previous reference, and whether it closed (GitLab lists).
    let mut previous: Option<(usize, bool)> = None;
    for reference in found.iter_mut() {
        let mut closing = keyword_before(&text[..reference.range.start], kind);
        if !closing
            && kind == ForgeKind::GitLab
            && let Some((end, true)) = previous
        {
            closing = list_separator(&text[end..reference.range.start]);
        }
        closing &= reference.kind != Some(ItemKind::PullRequest);
        reference.closing = closing;
        previous = Some((reference.range.end, closing));
    }
}

/// `before` ends with a closing keyword, an optional `:` and at least one
/// space (on GitLab, `issue` or `issues` may follow the keyword).
fn keyword_before(before: &str, kind: ForgeKind) -> bool {
    fn spaced(text: &str) -> Option<&str> {
        let trimmed = text.trim_end_matches([' ', '\t']);
        (trimmed.len() < text.len()).then_some(trimmed)
    }
    let Some(mut rest) = spaced(before) else {
        return false;
    };
    if kind == ForgeKind::GitLab {
        let word = last_word(rest);
        if (word.eq_ignore_ascii_case("issue") || word.eq_ignore_ascii_case("issues"))
            && let Some(shorter) = spaced(&rest[..rest.len() - word.len()])
        {
            rest = shorter;
        }
    }
    let rest = rest.strip_suffix(':').unwrap_or(rest);
    let word = last_word(rest);
    let start = rest.len() - word.len();
    !word.is_empty()
        && rest[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word_char(c))
        && closing_keywords(kind)
            .iter()
            .any(|keyword| keyword.eq_ignore_ascii_case(word))
}

/// The letters at the end of `text`.
fn last_word(text: &str) -> &str {
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphabetic())
        .last()
        .map_or(text.len(), |(at, _)| at);
    &text[start..]
}

/// What GitLab's pattern allows between the issues of one closing list:
/// ` *,? +and +` or ` *,? *`.
fn list_separator(between: &str) -> bool {
    let lead = between.trim_start_matches(' ');
    let (comma, rest) = match lead.strip_prefix(',') {
        Some(rest) => (true, rest),
        None => (false, lead),
    };
    let word = rest.trim_start_matches(' ');
    if word.is_empty() {
        return true;
    }
    // The ` +` before `and`: after the comma, or before it when there is none.
    let spaced = if comma {
        word.len() < rest.len()
    } else {
        lead.len() < between.len()
    };
    spaced
        && word
            .strip_prefix("and")
            .is_some_and(|after| !after.is_empty() && after.trim_start_matches(' ').is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HUB: &str = "github.com";
    const LAB: &str = "gitlab.com";
    const FJ: &str = "forgejo.example.com";

    fn context_repo(kind: ForgeKind) -> RepoRef {
        match kind {
            ForgeKind::GitHub => RepoRef::new(HUB, "Lovelace", "review-sandbox"),
            ForgeKind::GitLab => RepoRef::new(LAB, "Lovelace", "review-sandbox"),
            ForgeKind::Forgejo => RepoRef::new(FJ, "cora", "review-sandbox"),
        }
    }

    /// (range text, `owner/name`, number, kind, closing).
    type Want<'a> = (&'a str, &'a str, u64, Option<ItemKind>, bool);

    const ISSUE: Option<ItemKind> = Some(ItemKind::Issue);
    const PULL: Option<ItemKind> = Some(ItemKind::PullRequest);
    const EITHER: Option<ItemKind> = None;

    fn check(kind: ForgeKind, cases: &[(&str, &[Want<'_>])]) {
        let repo = context_repo(kind);
        let context = RefContext { kind, repo: &repo };
        for (text, want) in cases {
            let got: Vec<_> = references(text, &context)
                .iter()
                .map(|r| {
                    assert_eq!(r.repo.host, repo.host, "{text}");
                    (
                        &text[r.range.clone()],
                        r.repo.path(),
                        r.number,
                        r.kind,
                        r.closing,
                    )
                })
                .collect();
            let want: Vec<_> = want
                .iter()
                .map(|&(range, path, number, kind, closing)| {
                    (range, path.to_owned(), number, kind, closing)
                })
                .collect();
            assert_eq!(got, want, "{kind}: {text:?}");
        }
    }

    #[test]
    fn github_references() {
        let here = "Lovelace/review-sandbox";
        check(
            ForgeKind::GitHub,
            &[
                ("See #12.", &[("#12", here, 12, EITHER, false)]),
                ("#1 at the start", &[("#1", here, 1, EITHER, false)]),
                (
                    "octo/hello-world#7 and octo/.github#2",
                    &[
                        ("octo/hello-world#7", "octo/hello-world", 7, EITHER, false),
                        ("octo/.github#2", "octo/.github", 2, EITHER, false),
                    ],
                ),
                ("GH-26 is GitHub's", &[("GH-26", here, 26, EITHER, false)]),
                ("xGH-26 and gh-26", &[]),
                (
                    "https://github.com/octo/r/issues/5 and https://github.com/octo/r/pull/6/files.",
                    &[
                        (
                            "https://github.com/octo/r/issues/5",
                            "octo/r",
                            5,
                            ISSUE,
                            false,
                        ),
                        (
                            "https://github.com/octo/r/pull/6/files",
                            "octo/r",
                            6,
                            PULL,
                            false,
                        ),
                    ],
                ),
                (
                    "[link](https://github.com/octo/r/issues/9#issuecomment-1)",
                    &[(
                        "https://github.com/octo/r/issues/9#issuecomment-1",
                        "octo/r",
                        9,
                        ISSUE,
                        false,
                    )],
                ),
                // Another host, another path, a fragment: skipped whole.
                (
                    "https://gitlab.com/a/b/-/issues/3 https://example.com/page#123",
                    &[],
                ),
                ("https://github.com/octo/r/blob/main/x.rs#L12", &[]),
                // a/b/c is not a GitHub repository.
                ("a/b/c#4", &[]),
                ("!5 is not a GitHub reference", &[]),
            ],
        );
    }

    #[test]
    fn gitlab_references() {
        let here = "Lovelace/review-sandbox";
        check(
            ForgeKind::GitLab,
            &[
                (
                    "#3 and !4",
                    &[("#3", here, 3, ISSUE, false), ("!4", here, 4, PULL, false)],
                ),
                (
                    "group/sub/project#8, group/sub/project!9",
                    &[
                        ("group/sub/project#8", "group/sub/project", 8, ISSUE, false),
                        ("group/sub/project!9", "group/sub/project", 9, PULL, false),
                    ],
                ),
                (
                    "https://gitlab.com/g/s/p/-/merge_requests/2/diffs and https://gitlab.com/g/p/-/work_items/5",
                    &[
                        (
                            "https://gitlab.com/g/s/p/-/merge_requests/2/diffs",
                            "g/s/p",
                            2,
                            PULL,
                            false,
                        ),
                        (
                            "https://gitlab.com/g/p/-/work_items/5",
                            "g/p",
                            5,
                            ISSUE,
                            false,
                        ),
                    ],
                ),
                // The sibling-project shorthand is not recognized.
                ("project#8", &[]),
                ("Wow!3 and ![image](x.png)", &[]),
                ("GH-3", &[]),
            ],
        );
    }

    #[test]
    fn forgejo_references() {
        let here = "cora/review-sandbox";
        check(
            ForgeKind::Forgejo,
            &[
                (
                    "#2, ada/tools#3",
                    &[
                        ("#2", here, 2, EITHER, false),
                        ("ada/tools#3", "ada/tools", 3, EITHER, false),
                    ],
                ),
                (
                    "https://forgejo.example.com/cora/review-sandbox/pulls/4 <https://forgejo.example.com/ada/t/issues/1>",
                    &[
                        (
                            "https://forgejo.example.com/cora/review-sandbox/pulls/4",
                            here,
                            4,
                            PULL,
                            false,
                        ),
                        (
                            "https://forgejo.example.com/ada/t/issues/1",
                            "ada/t",
                            1,
                            ISSUE,
                            false,
                        ),
                    ],
                ),
                // Forgejo writes `/pulls/`, not GitHub's `/pull/`.
                ("https://forgejo.example.com/cora/r/pull/4", &[]),
                ("!4", &[]),
            ],
        );
    }

    #[test]
    fn code_is_skipped() {
        let here = "Lovelace/review-sandbox";
        check(
            ForgeKind::GitHub,
            &[
                (
                    "`#1` and ``a ` #2`` but #3",
                    &[("#3", here, 3, EITHER, false)],
                ),
                (
                    "Text #1\n```rust\nlet x = #2;\n```\nafter #3",
                    &[
                        ("#1", here, 1, EITHER, false),
                        ("#3", here, 3, EITHER, false),
                    ],
                ),
                (
                    "~~~~\n#1\n~~~\nstill code #2\n~~~~\n#3",
                    &[("#3", here, 3, EITHER, false)],
                ),
                // An unclosed fence runs to the end.
                ("#1\n   ```\n#2", &[("#1", here, 1, EITHER, false)]),
                // Four spaces of indentation is not a fence.
                ("    ```\n#2", &[("#2", here, 2, EITHER, false)]),
                // An unmatched backtick is literal; a span stops at a blank line.
                ("a ` #1", &[("#1", here, 1, EITHER, false)]),
                ("`a\n\n#1`", &[("#1", here, 1, EITHER, false)]),
                ("\\`#1`", &[("#1", here, 1, EITHER, false)]),
            ],
        );
    }

    #[test]
    fn false_positives() {
        check(
            ForgeKind::GitHub,
            &[
                ("# Heading\n## Notes", &[]),
                ("C# and F#1 and x#2", &[]),
                ("colors #fff #12ab #0f0", &[]),
                ("&#123; \\#4 ##5 #0 #012", &[]),
                ("mail me@host/x#1", &[]),
                ("./x#1 a/#2", &[]),
                ("#12é", &[]),
            ],
        );
        let here = "Lovelace/review-sandbox";
        // A color that is all digits is a reference, as on the forges.
        check(
            ForgeKind::GitHub,
            &[(
                "color: #123; (#4)",
                &[
                    ("#123", here, 123, EITHER, false),
                    ("#4", here, 4, EITHER, false),
                ],
            )],
        );
    }

    #[test]
    fn closing_keywords_per_forge() {
        let here = "Lovelace/review-sandbox";
        check(
            ForgeKind::GitHub,
            &[
                (
                    "Fixes #1, closes: #2, RESOLVED octo/r#3",
                    &[
                        ("#1", here, 1, EITHER, true),
                        ("#2", here, 2, EITHER, true),
                        ("octo/r#3", "octo/r", 3, EITHER, true),
                    ],
                ),
                (
                    "Fixes https://github.com/octo/r/issues/4 and closes https://github.com/octo/r/pull/5",
                    &[
                        (
                            "https://github.com/octo/r/issues/4",
                            "octo/r",
                            4,
                            ISSUE,
                            true,
                        ),
                        ("https://github.com/octo/r/pull/5", "octo/r", 5, PULL, false),
                    ],
                ),
                // A keyword per reference; the word must stand alone and be
                // followed by a space (`fixes#4` is no reference at all).
                (
                    "Fixes #1, #2 prefixes #3 fixes#4 fixing #5",
                    &[
                        ("#1", here, 1, EITHER, true),
                        ("#2", here, 2, EITHER, false),
                        ("#3", here, 3, EITHER, false),
                        ("#5", here, 5, EITHER, false),
                    ],
                ),
                ("Fixes GH-7", &[("GH-7", here, 7, EITHER, true)]),
            ],
        );
        check(
            ForgeKind::GitLab,
            &[
                (
                    "Closes #1, #2, and #3 #4; implementing issue #5. Closes !6 #7",
                    &[
                        ("#1", here, 1, ISSUE, true),
                        ("#2", here, 2, ISSUE, true),
                        ("#3", here, 3, ISSUE, true),
                        ("#4", here, 4, ISSUE, true),
                        ("#5", here, 5, ISSUE, true),
                        ("!6", here, 6, PULL, false),
                        ("#7", here, 7, ISSUE, false),
                    ],
                ),
                (
                    "issue #1 and #2",
                    &[("#1", here, 1, ISSUE, false), ("#2", here, 2, ISSUE, false)],
                ),
            ],
        );
        check(
            ForgeKind::Forgejo,
            &[(
                "Resolves #8, implements #9",
                &[
                    ("#8", "cora/review-sandbox", 8, EITHER, true),
                    ("#9", "cora/review-sandbox", 9, EITHER, false),
                ],
            )],
        );
    }

    #[test]
    fn offsets_are_bytes_in_non_ascii_text() {
        let repo = context_repo(ForgeKind::GitHub);
        let context = RefContext {
            kind: ForgeKind::GitHub,
            repo: &repo,
        };
        let text = "Behebt: “#12” – fixes 🦀 #3, schließt https://github.com/o/r/issues/4…";
        let found = references(text, &context);
        let ranges: Vec<&str> = found.iter().map(|r| &text[r.range.clone()]).collect();
        // The ellipsis after the URL is punctuation, not part of it.
        assert_eq!(ranges, ["#12", "#3", "https://github.com/o/r/issues/4"]);
        assert_eq!(found[0].range.start, text.find("#12").unwrap());
        assert_eq!(found[2].number, 4);
        // The emoji is not a word: `fixes 🦀 #3` has no keyword right before.
        assert!(found.iter().all(|r| !r.closing));
        let spaced = references("Fixes  #3", &context);
        assert_eq!((spaced[0].range.clone(), spaced[0].closing), (7..9, true));
    }

    #[test]
    fn list_separators() {
        for (text, ok) in [
            ("", true),
            (" ", true),
            (", ", true),
            (" , ", true),
            (" and ", true),
            (", and ", true),
            ("and ", false),
            (" andx ", false),
            (" or ", false),
            ("; ", false),
        ] {
            assert_eq!(list_separator(text), ok, "{text:?}");
        }
    }
}
