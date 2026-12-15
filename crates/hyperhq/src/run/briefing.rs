//! The run's briefing: what the agent needs to start, capped in size. More is fetched on demand
//! through HyperHQ's MCP tools (spec §6.2).

use std::borrow::Cow;

pub const BRIEFING_CAP: usize = 32 * 1024;
pub const COMMENT_CAP: usize = 4 * 1024;
pub const LAST_COMMENTS: usize = 10;
pub const TRUNCATED: &str = "[truncated: use the get_comments tool for the full history]";

pub struct TaskView {
    pub id: String,
    pub title: String,
    pub description: String,
    /// Mission and goal chain, root first: the agent's "why" (spec §4).
    pub why: Vec<String>,
}

pub struct CommentView {
    pub author: String,
    pub body: String,
    pub created_ms: i64,
}

fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// The backtick fence `text` leaves open: where it starts and how long it is.
// shortcut: backtick fences only (what a webhook's data section uses), add ~~~ if data ever gets one.
fn open_fence(text: &str) -> Option<(usize, usize)> {
    let mut open = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let indent = line.len() - line.trim_start_matches(' ').len();
        let rest = line[indent..].trim_end();
        let tail = rest.trim_start_matches('`');
        let ticks = rest.len() - tail.len();
        if indent <= 3 && ticks >= 3 {
            match open {
                None if !tail.contains('`') => open = Some((at, ticks)),
                Some((_, n)) if tail.is_empty() && ticks >= n => open = None,
                _ => {}
            }
        }
        at += line.len();
    }
    open
}

/// `cut` for Markdown: a cut never leaves a fence open, so what follows is not read as fenced data.
fn cut_markdown(s: &str, max: usize) -> Cow<'_, str> {
    let short = cut(s, max);
    if short.len() == s.len() {
        return short.into();
    }
    let Some((start, ticks)) = open_fence(short) else {
        return short.into();
    };
    let close = format!("\n{}", "`".repeat(ticks));
    let body = cut(short, max.saturating_sub(close.len()));
    // No room to close it: leave the whole fence out.
    if body.len() < start + ticks {
        return s[..start].into();
    }
    format!("{body}{close}").into()
}

/// Why this run was woken, where the task text alone does not say it.
pub fn trigger_note(trigger: &str, status: &str) -> Option<&'static str> {
    match (trigger, status) {
        // Blocked: the reviewer asked a person, and the answer woke it to finish the review.
        ("review", "in_review" | "blocked") => Some(
            "# Your part\n\nYou are this task's reviewer. Check the result (thread, attached documents, results). \
             If it is good, set the status to done. Otherwise comment what is missing and set the status to open, \
             which sends it back to its assignee.\n",
        ),
        ("review", _) => Some(
            "# Your part\n\nThis task, which you asked for, is done. Check the result against what you needed. \
             If something is missing, comment what and set the status to open.\n",
        ),
        ("triage", _) => Some(
            "# Your part\n\nYou lead the department this task was handed to. Do not do the work yourself and \
             do not set a status: decide who in your department should do it, and give it to them with the \
             triage tool (list_inbox shows everything that waits). If nobody fits, ask a person with ask_human.\n",
        ),
        ("approval", _) => Some(
            "# Your part\n\nWhat you asked for was decided (or, for a gate request, may have expired).\n\n\
             - A plan: the decision is a comment near the end of the thread. If it was approved, its sub-tasks \
             exist now (get_task lists them): do not propose the plan again, do not do the sub-tasks here and do \
             not set a status. End this run; you are woken when they are all done. If it was rejected, read the \
             reason and act on it.\n\
             - A tool you were waiting to use (also request_sudo): call it again for the same command or file. \
             HyperHQ runs exactly what the person saw; if you had written something else, read the file again.\n\
             - A gate request: get_approval has the outcome (and a credential if approved).\n\n\
             Unless an approved plan is under way, set the status to done with the set_status tool when the work \
             is finished.\n",
        ),
        ("resume_after_shutdown" | "resume_after_host_lost", _) => Some(
            "# Your part\n\nYour previous run on this task was cut off (a restart, or a remote host that went away). Before redoing work, check \
             the thread, your task folder and earlier results for what it already did. Do not repeat steps with \
             outside effects that already happened (comments, issues, mails, changes elsewhere). Then go on, and \
             set the status to done with the set_status tool when you are finished; while an approved plan's \
             sub-tasks are open, end the run without a status instead.\n",
        ),
        ("continue", _) => Some(
            "# Your part\n\nYour previous run on this task ended without setting a status. If work is left, \
             go on with it. When the task is finished, set the status to done with the set_status tool. If you \
             cannot go on without a person, ask them with ask_human. If you end without a status again, a person \
             has to check the task. While sub-tasks of this task are open, end the run without a status \
             instead: you are woken when they are all finished.\n",
        ),
        ("mention" | "mention_retry", "done") => Some(
            "# Your part\n\nA person mentioned you on a finished task. Read the latest comment. If it only needs \
             an answer, reply and leave the task as it is. If it asks you to do more work on this task, call \
             take_over, then end this run without doing the work here.\n",
        ),
        // A mentioned agent only answers; it cannot set the status.
        ("mention" | "agent_mention" | "mention_retry", _) => None,
        ("comment" | "agent_comment", _) => Some(
            "# Your part\n\nA new comment was posted in this task's thread (the latest one); read it and respond \
             or act on it. Comments without an @name on your own task are addressed to you. Where a person's \
             newer comment differs from the task description, the comment wins.\n\n\
             # When you are finished\n\nSet the status to done with the set_status tool. If you end without it, \
             you are woken once more to finish; after that a person has to check the task. While sub-tasks of this task are open, do not \
             set it to done: end the run without a status, you are woken when they are all finished.\n",
        ),
        _ => Some(
            "# When you are finished\n\nSet the status to done with the set_status tool. If you end without it, \
             you are woken once more to finish; after that a person has to check the task. While sub-tasks of this task are open, do not \
             set it to done: end the run without a status, you are woken when they are all finished.\n",
        ),
    }
}

/// Who the agent is: an AGENT.md body need not repeat the name people @mention it by.
pub fn identity(name: &str, title: Option<&str>, department: &str) -> String {
    // Titles and department names are not length-checked; the line must stay far below the cap.
    let title = title
        .filter(|t| !t.trim().is_empty())
        .map(|t| format!("{}, ", cut(t, 200)));
    format!(
        "You are @{name} ({}department {}).\n\n",
        title.unwrap_or_default(),
        cut(department, 200)
    )
}

/// `finish` posts the run's last message (or its `report`) as a comment, whatever the trigger.
/// Appended to the prompt of a run on a macOS runner (mac remote runner design).
pub const MAC_NOTE: &str = "\n\nYou work on a Mac (a virtual machine of your own) with Xcode and a screen. \
Your run is sandboxed, so tools that sandbox themselves cannot nest: use `swift build --disable-sandbox` \
and `swift test --disable-sandbox`; Xcode's own package and script sandboxes are already off. \
To test apps, start them with `open`, take screenshots with `screencapture` and read them. \
They run outside your sandbox, where only `kill -9` reaches them (a plain `kill` is refused). \
To click and type in them, use `/usr/local/hyperhq/bin/hyperhq ui`, not \
`osascript` with System Events, which fails in the sandbox. `ui apps` lists the apps; \
`ui tree <app> [--find TEXT]` lists their elements, each with a ref; `ui click <app> <ref>` presses \
one, or puts the cursor into a text field; `ui set <app> <ref> <text>` replaces a field's value; \
`ui type <app> <text>` types where the cursor is and `ui key <app> <combo>` sends one key (e.g. \
return, tab, cmd+a). A ref goes stale when the interface \
changes: run `tree` again, and check there or with a screenshot that a step did what you meant. \
You cannot click or type inside the iOS Simulator: check an iOS app with `xcodebuild test` and screenshots. \
Homebrew is read-only, so `brew install` and a plain `npm install -g` fail: use `npx` or \
`npm install -g --prefix \"$HOME/.npm-global\"` (then call the tool by its path in `$HOME/.npm-global/bin`, \
which is not on your PATH), and say in your report if you need a tool that is missing.";

/// Added to `MAC_NOTE` for runs that may use `request_sudo`.
pub const SUDO_NOTE: &str = " `sudo` itself does not start in your sandbox. For one command as root, or for \
`brew install`, use the request_sudo tool: an admin decides, and it returns the output. If a call ended \
before the output was there, make exactly the same call again to fetch it. Keep the files the command needs \
in your task folder: your private folders are deleted when this run ends.";

pub const REPORT_NOTE: &str = "\n# Your report\n\nYour final message is posted to the thread as your report; \
                               do not post the same text with the comment tool.\n";

/// For a manager whose sub-tasks are all finished, with `subtask_notices: lead`.
pub const ROLL_UP_NOTE: &str = "\n# Your roll-up\n\nAll sub-tasks of this task are finished, and people were not told \
                                about each one. Once you have checked their results, post one short roll-up \
                                with the report tool: what was done, what is open, and what needs a decision.\n";

/// For an agent whose question a person answered since its last run.
pub const ANSWER_NOTE: &str = "\n# Your question\n\nA person answered your question; the answer is the latest comment \
                               in the thread. Do not ask it again; continue with the answer.\n";

/// Asks the assignee for a real title when the task's title is only the start of its description
/// (the web form drafts it that way). Reviewers, leads and mentioned agents leave it alone.
pub fn title_note(trigger: &str, title: &str, description: &str) -> &'static str {
    let start = title.strip_suffix('…').unwrap_or(title).trim();
    let others = matches!(
        trigger,
        "review" | "triage" | "mention" | "agent_mention" | "mention_retry"
    );
    let drafted =
        !start.is_empty() && description.trim().len() > start.len() && description.trim_start().starts_with(start);
    if others || !drafted {
        return "";
    }
    "# Title\n\nThe title is only the start of the description. If it does not say what the task is about, \
     give the task a short title (a few words) with the set_title tool.\n"
}

/// `comments` must be in chronological order; only the last `LAST_COMMENTS` are used.
pub fn build(task: &TaskView, comments: &[CommentView], cap: usize) -> String {
    let mut out = String::new();
    if !task.why.is_empty() {
        out.push_str("# Why\n\n");
        for line in &task.why {
            out.push_str(cut(line, 1024));
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str(&format!("# Task\n\nTask id: {}\n\n## {}\n\n", task.id, task.title));
    let reserve = TRUNCATED.len() + 2;
    let desc_room = cap.saturating_sub(out.len() + reserve) / 2;
    out.push_str(&cut_markdown(&task.description, desc_room));
    let mut truncated = task.description.len() > desc_room || comments.len() > LAST_COMMENTS;
    out.push_str("\n\n");

    if !comments.is_empty() {
        out.push_str("## Recent comments (newest last)\n\n");
        let recent = &comments[comments.len().saturating_sub(LAST_COMMENTS)..];
        let room = cap.saturating_sub(out.len() + reserve);
        truncated |= push_comments(&mut out, recent, room);
    }
    if truncated {
        out.push_str(TRUNCATED);
        out.push('\n');
    }
    out
}

/// Appends as many of `comments` (chronological) as fit into `room`, newest first, in chronological
/// order. Returns true if any was left out or cut.
fn push_comments(out: &mut String, comments: &[CommentView], mut room: usize) -> bool {
    let mut truncated = false;
    let mut kept = Vec::new();
    for c in comments.iter().rev() {
        let body = cut_markdown(&c.body, COMMENT_CAP);
        let when = crate::worker::usage::utc_minute(c.created_ms);
        let block = format!("### {} ({when})\n\n{}\n\n", c.author, body);
        if block.len() > room {
            truncated = true;
            break;
        }
        truncated |= c.body.len() > COMMENT_CAP;
        room -= block.len();
        kept.push(block);
    }
    for block in kept.iter().rev() {
        out.push_str(block);
    }
    truncated
}

/// The prompt of a run that resumes the agent's session on the task (spec §6.4): the session
/// already holds the task and everything before, so only what is new since the last run. All new
/// comments (`comments`, chronological, without the agent's own) that fit, however many wakes
/// were folded into this run.
pub fn follow_up(status: &str, trigger: &str, comments: &[CommentView], cap: usize) -> String {
    let mut out = format!(
        "# New since your last run on this task\n\nYou continue your session on this task. Task status: {status}. \
         Woken by: {trigger}.\n\n"
    );
    if comments.is_empty() {
        out.push_str("No new comments in the thread.\n\n");
        return out;
    }
    out.push_str(&format!(
        "## New comments (newest last)\n\n{} new comment(s) since your last run started. Read all of them, \
         not only the latest, and act on each.\n\n",
        comments.len()
    ));
    let reserve = TRUNCATED.len() + 2;
    let room = cap.saturating_sub(out.len() + reserve);
    if push_comments(&mut out, comments, room) {
        out.push_str(TRUNCATED);
        out.push('\n');
    }
    out
}

/// A comment handed to a run while it works (steer, spec §6.4), as a user message of its session.
pub fn steer_message(comment: &CommentView) -> String {
    let mut out = String::from(
        "# New comment on this task, posted while you work\n\nRead it now and take it into account in \
         what you are doing. Your final message is still posted to the thread as your report.\n\n",
    );
    push_comments(&mut out, std::slice::from_ref(comment), usize::MAX);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(title: &str, desc: &str) -> TaskView {
        TaskView {
            id: "t1".into(),
            title: title.into(),
            description: desc.into(),
            why: vec![],
        }
    }

    fn c(body: &str, i: i64) -> CommentView {
        CommentView {
            author: format!("a{i}"),
            body: body.into(),
            created_ms: i,
        }
    }

    #[test]
    fn a_steered_comment_names_its_author_and_keeps_the_report_rule() {
        let m = steer_message(&c("please also check the logs", 0));
        assert!(
            m.contains("### a0 (") && m.contains("please also check the logs"),
            "{m}"
        );
        assert!(m.contains("final message is still posted"), "{m}");
        let long = steer_message(&c(&"x".repeat(COMMENT_CAP * 3), 0));
        assert!(long.len() < COMMENT_CAP * 2, "capped like a briefing comment");
    }

    #[test]
    fn wakes_after_a_decision_or_a_restart_say_what_happened() {
        let approval = trigger_note("approval", "in_progress").unwrap();
        assert!(approval.contains("do not propose the plan again"), "{approval}");
        assert!(
            approval.contains("get_approval")
                && approval.contains("call it again")
                && approval.contains("exactly what the person saw"),
            "{approval}"
        );
        let resume = trigger_note("resume_after_shutdown", "in_progress").unwrap();
        assert!(
            resume.contains("cut off (a restart") && resume.contains("Do not repeat"),
            "{resume}"
        );
        let lost = trigger_note("resume_after_host_lost", "in_progress").unwrap();
        assert!(lost.contains("remote host that went away"), "{lost}");
        assert!(
            resume.contains("set_status"),
            "a resumed run still finishes the task: {resume}"
        );
    }

    #[test]
    fn a_mention_on_a_done_task_offers_the_takeover() {
        assert!(trigger_note("mention", "done").unwrap().contains("take_over"));
        assert!(trigger_note("mention_retry", "done").unwrap().contains("take_over"));
        assert_eq!(trigger_note("mention", "open"), None);
        assert_eq!(trigger_note("agent_mention", "done"), None);
    }

    #[test]
    fn a_comment_wake_says_to_answer_the_latest_comment() {
        for trigger in ["comment", "agent_comment"] {
            let note = trigger_note(trigger, "in_progress").unwrap();
            assert!(
                note.contains("(the latest one)")
                    && note.contains("without an @name on your own task are addressed to you")
                    && note.contains("differs from the task description, the comment wins"),
                "{note}"
            );
            assert!(note.contains("set_status"), "{note}");
            assert!(note.contains("While sub-tasks of this task are open"), "{note}");
        }
        let plain = trigger_note("assignment", "open").unwrap();
        assert!(plain.contains("While sub-tasks of this task are open"), "{plain}");
        assert!(!trigger_note("assignment", "open").unwrap().contains("latest one"));
        assert_eq!(trigger_note("mention", "in_progress"), None);
    }

    #[test]
    fn asks_for_a_title_only_when_it_is_drafted_from_the_description() {
        let desc = "Please look at the login page, it breaks on phones since the last release";
        assert!(
            title_note(
                "assigned",
                "Please look at the login page, it breaks on phones since…",
                desc
            )
            .contains("set_title")
        );
        assert!(title_note("assigned", "Please look at the login", desc).contains("set_title"));
        assert_eq!(title_note("assigned", "Login breaks on phones", desc), "");
        assert_eq!(title_note("assigned", "Fix login", "Fix login"), "");
        assert_eq!(title_note("mention", "Please look at the login", desc), "");
    }

    #[test]
    fn names_the_agent_as_people_mention_it() {
        assert_eq!(
            identity("ops-lead", Some("Head of Ops"), "Ops"),
            "You are @ops-lead (Head of Ops, department Ops).\n\n"
        );
        assert_eq!(
            identity("dev", None, "General"),
            "You are @dev (department General).\n\n"
        );
        assert_eq!(
            identity("dev", Some(" "), "General"),
            "You are @dev (department General).\n\n"
        );
        assert!(REPORT_NOTE.contains("final message is posted") && REPORT_NOTE.contains("comment tool"));
    }

    #[test]
    fn huge_history_fits_cap() {
        let comments: Vec<_> = (0..500).map(|i| c(&"x".repeat(2_000), i)).collect();
        let b = build(&t("Title", &"d".repeat(100_000)), &comments, BRIEFING_CAP);
        assert!(b.len() <= BRIEFING_CAP, "{}", b.len());
        assert!(b.contains(TRUNCATED));
        assert!(b.contains("# Task") && b.contains("## Title"));
        assert!(b.contains("### a499"), "newest comment kept");
    }

    /// A fenced section of outside data, as a routine writes it.
    fn fenced(data: &str, fence: &str) -> String {
        format!("## Data from the webhook\n\n{fence}\n{data}\n{fence}")
    }

    /// Whether the line `needle` stands inside a backtick fence.
    fn in_fence(text: &str, needle: &str) -> bool {
        let mut open = 0;
        for line in text.lines() {
            if line.starts_with(needle) {
                return open > 0;
            }
            let ticks = line.len() - line.trim_start_matches('`').len();
            if open == 0 && ticks >= 3 {
                open = ticks;
            } else if open > 0 && ticks >= open && ticks == line.len() {
                open = 0;
            }
        }
        panic!("{needle} is missing in {text}");
    }

    #[test]
    fn cut_comment_keeps_its_fence_closed() {
        let data = fenced(&"x\n".repeat(COMMENT_CAP), "````");
        let b = build(&t("T", "D"), &[c(&data, 1), c("from a person", 2)], BRIEFING_CAP);
        assert!(b.contains(TRUNCATED));
        assert!(!in_fence(&b, "### a2"), "{b}");
        assert!(b.contains("x\n"), "the data is still shown");
    }

    #[test]
    fn cut_description_keeps_its_fence_closed() {
        let data = fenced(&"x\n".repeat(BRIEFING_CAP), "```");
        let b = build(&t("T", &data), &[c("from a person", 1)], BRIEFING_CAP);
        assert!(b.len() <= BRIEFING_CAP, "{}", b.len());
        assert!(!in_fence(&b, "## Recent comments"), "{b}");
    }

    #[test]
    fn a_fence_too_long_to_close_is_left_out() {
        for n in [3_000, 20_000] {
            let ticks = "`".repeat(n);
            let data = fenced(&ticks, &format!("{ticks}`"));
            let b = build(&t("T", "D"), &[c(&data, 1), c("from a person", 2)], BRIEFING_CAP);
            assert!(!in_fence(&b, "### a2"), "{n}");
            assert!(!b.contains("````"), "{n}");
        }
    }

    #[test]
    fn comment_times_read_as_utc() {
        let out = build(&t("t", "d"), &[c("hello", 0)], BRIEFING_CAP);
        assert!(out.contains("(1970-01-01 00:00 UTC)"), "{out}");
    }

    #[test]
    fn keeps_newest_comments_last() {
        let comments: Vec<_> = (0..12).map(|i| c(&format!("body{i}"), i)).collect();
        let b = build(&t("T", "D"), &comments, BRIEFING_CAP);
        assert!(!b.contains("body1\n"));
        assert!(b.find("body2").unwrap() < b.find("body11").unwrap());
        assert!(b.contains(TRUNCATED), "older comments exist");
    }

    #[test]
    fn why_comes_first() {
        let mut task = t("T", "D");
        task.why = vec!["Mission: M".into(), "Goal: G".into()];
        let b = build(&task, &[], BRIEFING_CAP);
        assert!(b.starts_with("# Why\n\nMission: M\nGoal: G\n\n# Task"), "{b}");
    }

    #[test]
    fn small_task_is_not_marked_truncated() {
        let b = build(&t("T", "D"), &[c("hello", 1)], BRIEFING_CAP);
        assert!(!b.contains(TRUNCATED));
    }

    #[test]
    fn truncates_on_char_boundary() {
        let b = build(&t("T", &"ü".repeat(40_000)), &[c(&"€".repeat(5_000), 1)], BRIEFING_CAP);
        assert!(b.len() <= BRIEFING_CAP);
        assert!(std::str::from_utf8(b.as_bytes()).is_ok());
    }

    #[test]
    fn a_follow_up_shows_every_new_comment_and_no_task_text() {
        let comments: Vec<_> = (0..12).map(|i| c(&format!("body{i}"), i)).collect();
        let b = follow_up("in_progress", "comment", &comments, BRIEFING_CAP);
        assert!(b.contains("12 new comment(s)"), "{b}");
        assert!(b.contains("body0\n") && b.find("body0").unwrap() < b.find("body11").unwrap());
        assert!(!b.contains("# Task"), "the session already has the task");
        assert!(!b.contains(TRUNCATED));
        let none = follow_up("open", "dependency_done", &[], BRIEFING_CAP);
        assert!(none.contains("No new comments") && none.contains("Woken by: dependency_done"));
        let big: Vec<_> = (0..20).map(|i| c(&"x".repeat(4_000), i)).collect();
        let b = follow_up("open", "comment", &big, BRIEFING_CAP);
        assert!(b.len() <= BRIEFING_CAP && b.contains(TRUNCATED));
    }
}
