//! Zero-LLM-Token `<10ms` Instant Command Router for Aether v5.0.
//!
//! Executes everyday hands-free Live Voice and Quick Task utterances locally in **<0.2ms**
//! (`0` model tokens, `0` screenshot round-trips), supporting:
//! - Multilingual emergency stop words (`"stop"`, `"ruk jao"`, `"bas karo"`, `"arrête"`, `"停止"`)
//! - Repeat last action (`"again"`, `"do that again"`, `"a little more"`)
//! - Live open-window focus/switch (`"switch to / focus / bring up <window title>"`)
//! - Built-in (`YouTube`, `Chrome`, `GitHub`) & custom Quick Tasks, direct URLs, and apps
//! - Window/tab/system hotkeys (`minimize`, `maximize`, `snap left/right`, `close tab`, etc.)
//! - Fuzzy-scored UIA clicks, double-clicks, right-clicks, and `"where is ..."` annotations
//! - Voice dictation / field typing (`"type <text> [into <field>] [and press enter]"`)
//! - Safe compound chaining (up to 4 instant clauses with a `250ms` settle pause after app focus)
//!
//! Conservatively returns `None` whenever any clause requires complex reasoning so Antigravity
//! handles multi-step visual planning seamlessly.

use serde::{Deserialize, Serialize};

use crate::memory::{is_browser_app_key, normalize_app_key, SessionMemory};
use crate::protocol::{
    builtin_quick_tasks, AnnotationKind, AnnotationMark, FocusOrOpenRequest, QuickTask,
    SwarmAction, UiElement, WindowInfo,
};

/// Internal `SessionMemory` note key storing the last repeatable instant route for `"again"`.
const LAST_INSTANT_ROUTE_KEY: &str = "_aether_last_instant_route";

/// Fast-path execution target produced by [`try_route_instant`] / [`try_route_instant_with_windows`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "route_kind", rename_all = "snake_case")]
pub enum InstantRoute {
    /// Immediate `<1ms` hardware-equivalent emergency stop.
    EmergencyStop { reason: String },
    /// Single-window focus/launch or URL navigation via `WindowController::focus_or_open`.
    FocusOrOpen(FocusOrOpenRequest),
    /// Custom `QuickTask` whose `prompt_template` expanded into a prompt for Antigravity.
    QuickTaskPrompt {
        task_id: String,
        expanded_prompt: String,
    },
    /// Click-through Skydive ring/callout highlighting a UI element without touching the OS mouse.
    Annotate {
        marks: Vec<AnnotationMark>,
        summary: String,
    },
    /// Immediate `Skydive` single-cursor action sequence (scroll, hotkey, typing, or UIA click).
    Actions {
        actions: Vec<SwarmAction>,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uia_element_id: Option<usize>,
    },
}

impl InstantRoute {
    /// Concise human-readable description for Live Voice Pill feedback & `SessionMemory`.
    pub fn summary(&self) -> String {
        match self {
            InstantRoute::EmergencyStop { reason } => format!("Emergency stop ({reason})"),
            InstantRoute::FocusOrOpen(req) => match req.url.as_deref() {
                Some(url) => format!("Open {} -> {}", req.app, url),
                None => format!("Focus or open {}", req.app),
            },
            InstantRoute::QuickTaskPrompt {
                task_id,
                expanded_prompt,
            } => format!("Quick task '{task_id}': {expanded_prompt}"),
            InstantRoute::Annotate { summary, .. } => summary.clone(),
            InstantRoute::Actions { summary, .. } => summary.clone(),
        }
    }

    /// Convert actionable routes (`FocusOrOpen` or `Actions`) directly into a `Vec<SwarmAction>`
    /// ready for `Skydive` slot-0 execution.
    pub fn into_swarm_actions(self) -> Option<Vec<SwarmAction>> {
        match self {
            InstantRoute::EmergencyStop { .. }
            | InstantRoute::QuickTaskPrompt { .. }
            | InstantRoute::Annotate { .. } => None,
            InstantRoute::FocusOrOpen(req) => Some(vec![SwarmAction::FocusOrOpen {
                app: req.app,
                title_hint: req.title_hint,
                url: req.url,
                args: req.args,
                launch_if_missing: req.launch_if_missing,
            }]),
            InstantRoute::Actions { actions, .. } => Some(actions),
        }
    }
}

// ---------------------------------------------------------------------------
// Zero-Bloat Text Normalization & Multilingual Stop Matcher
// ---------------------------------------------------------------------------

fn normalize_utterance(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches(|c: char| {
        matches!(
            c,
            '.' | '!' | '?' | ',' | ';' | ':' | '"' | '\'' | '“' | '”' | '‘' | '’' | '¡' | '¿'
        )
    });
    if trimmed.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(trimmed.len());
    let mut prev_space = true;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        prev_space = false;
        match ch {
            'ê' | 'è' | 'é' | 'ë' | 'Ê' | 'È' | 'É' | 'Ë' => out.push('e'),
            'à' | 'á' | 'â' | 'ä' | 'À' | 'Á' | 'Â' | 'Ä' => out.push('a'),
            'ô' | 'ö' | 'ò' | 'ó' | 'Ô' | 'Ö' | 'Ò' | 'Ó' => out.push('o'),
            'û' | 'ü' | 'ù' | 'ú' | 'Û' | 'Ü' | 'Ù' | 'Ú' => out.push('u'),
            'î' | 'ï' | 'ì' | 'í' | 'Î' | 'Ï' | 'Ì' | 'Í' => out.push('i'),
            c if c.is_ascii_uppercase() => out.push(c.to_ascii_lowercase()),
            c => out.push(c),
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn clean_query_slice(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '.' | '?' | '!'));
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_space = true;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            prev_space = false;
            out.push(ch);
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Detect multilingual instant emergency-stop utterances (`<1ms`, zero false positives on UIA `"click Cancel"`
/// or search queries like `"search youtube for don't stop me now"`).
pub fn is_stop_command(text: &str) -> bool {
    let norm = normalize_utterance(text);
    if norm.is_empty() {
        return false;
    }

    let mut tokens = [""; 6];
    let mut count = 0usize;
    for tok in norm.split(' ') {
        let clean = tok.trim_matches(|c: char| {
            matches!(c, '.' | '!' | '?' | ',' | ';' | ':' | '"' | '\'')
        });
        if clean.is_empty() {
            continue;
        }
        if count >= 5 {
            return false;
        }
        tokens[count] = clean;
        count += 1;
    }
    if count == 0 {
        return false;
    }

    let is_wrapper = |w: &str| {
        matches!(
            w,
            "please" | "pls" | "plz" | "now" | "immediately" | "aether" | "hey" | "ok" | "okay"
        )
    };

    let mut start = 0usize;
    let mut end = count;
    while start < end && is_wrapper(tokens[start]) {
        start += 1;
    }
    while end > start && is_wrapper(tokens[end - 1]) {
        end -= 1;
    }

    match &tokens[start..end] {
        [single] => matches!(
            *single,
            "stop"
                | "cancel"
                | "abort"
                | "halt"
                | "freeze"
                | "bas"
                | "ruko"
                | "ruk"
                | "arrete"
                | "stopp"
                | "para"
                | "रुको"
                | "बस"
                | "停止"
        ),
        [first, second] => matches!(
            (*first, *second),
            ("ruk", "jao")
                | ("bas", "karo")
                | ("band", "karo")
                | ("stop", "it")
                | ("stop", "everything")
                | ("abort", "mission")
                | ("बंद", "करो")
                | ("रुक", "जाओ")
        ),
        _ => false,
    }
}

#[inline]
fn has_compound_clause(norm: &str) -> bool {
    norm.contains(" and then ")
        || norm.contains(" then ")
        || norm.contains(" after that ")
        || norm.contains(" followed by ")
        || norm.contains(" and ")
}

// ---------------------------------------------------------------------------
// Main `<10ms` Instant Command Router
// ---------------------------------------------------------------------------

/// Route `text` locally in `<10ms` with `0` LLM tokens (convenience wrapper without live windows).
pub fn try_route_instant(
    text: &str,
    ui_elements: &[UiElement],
    memory: &SessionMemory,
    custom_tasks: &[QuickTask],
) -> Option<InstantRoute> {
    try_route_instant_with_windows(text, ui_elements, &[], memory, custom_tasks)
}

/// Route `text` locally with live `open_windows`, `ui_elements`, `SessionMemory`, and `custom_tasks`.
pub fn try_route_instant_with_windows(
    text: &str,
    ui_elements: &[UiElement],
    open_windows: &[WindowInfo],
    memory: &SessionMemory,
    custom_tasks: &[QuickTask],
) -> Option<InstantRoute> {
    if is_stop_command(text) {
        return Some(InstantRoute::EmergencyStop {
            reason: clean_query_slice(text),
        });
    }

    let norm = normalize_utterance(text);
    if norm.is_empty() {
        return None;
    }

    // 1. Repeat last instant action ("again", "do that again", "a little more")
    if let Some(repeat_route) = try_match_repeat(&norm, memory) {
        return Some(repeat_route);
    }

    // 2. Single-clause match first (preserves "search youtube for cats and dogs" & "type a and b and press enter")
    if let Some(single) =
        try_route_single_clause(text, &norm, ui_elements, open_windows, memory, custom_tasks, true)
    {
        cache_repeatable_route(memory, &single);
        return Some(single);
    }

    // 3. Safe compound chaining (up to 4 clauses; fails closed if ANY clause is agentic/unmatched)
    if let Some(chained) =
        try_route_compound_clauses(text, &norm, ui_elements, open_windows, memory, custom_tasks)
    {
        cache_repeatable_route(memory, &chained);
        return Some(chained);
    }

    None
}

fn try_route_single_clause(
    raw_text: &str,
    norm: &str,
    ui_elements: &[UiElement],
    open_windows: &[WindowInfo],
    memory: &SessionMemory,
    custom_tasks: &[QuickTask],
    allow_search_with_and: bool,
) -> Option<InstantRoute> {
    // a. Voice dictation / field typing ("type hello world in search and press enter")
    if let Some(type_route) = try_match_typing(raw_text, norm, ui_elements) {
        return Some(type_route);
    }

    // b. Window title / process switching against live open_windows ("switch to / focus / bring up")
    if let Some(win_route) = try_match_live_window_switch(norm, open_windows) {
        return Some(win_route);
    }

    // c. Quick tasks, URLs, and known desktop apps
    if let Some(open_route) =
        try_match_quick_tasks_or_open(raw_text, norm, memory, custom_tasks, allow_search_with_and)
    {
        return Some(open_route);
    }

    // d. Guard single-clause hotkey/UIA matching when unresolved compound words remain
    if has_compound_clause(norm) {
        return None;
    }

    // e. Navigation, scrolling, window snapping, tab management, clipboard, media hotkeys
    if let Some(hotkey_route) = try_match_navigation_and_hotkeys(norm) {
        return Some(hotkey_route);
    }

    // f. "where is / point to / show me / highlight <target>" -> click-through ring annotation
    if let Some(ann_route) = try_match_uia_annotate(norm, ui_elements) {
        return Some(ann_route);
    }

    // g. Fuzzy-scored UIA click / double-click / right-click
    if let Some(uia_route) = try_match_uia_pointer_action(norm, ui_elements) {
        return Some(uia_route);
    }

    None
}

fn split_compound_clauses(raw: &str) -> Vec<String> {
    // Split sequentially on explicit temporal connectors first, then " and ".
    let mut parts = vec![raw.trim().to_string()];
    for delim in [" and then ", " after that ", " followed by ", " then ", " and "] {
        let mut next = Vec::new();
        for part in parts {
            let lower = part.to_ascii_lowercase();
            let mut cursor = 0usize;
            let mut found = false;
            while let Some(rel) = lower[cursor..].find(delim) {
                let idx = cursor + rel;
                let seg = part[cursor..idx].trim();
                if !seg.is_empty() {
                    next.push(seg.to_string());
                }
                cursor = idx + delim.len();
                found = true;
            }
            if found {
                let tail = part[cursor..].trim();
                if !tail.is_empty() {
                    next.push(tail.to_string());
                }
            } else {
                next.push(part);
            }
        }
        parts = next;
    }
    parts
}

fn try_route_compound_clauses(
    raw_text: &str,
    norm: &str,
    ui_elements: &[UiElement],
    open_windows: &[WindowInfo],
    memory: &SessionMemory,
    custom_tasks: &[QuickTask],
) -> Option<InstantRoute> {
    if !has_compound_clause(norm) {
        return None;
    }
    let clauses = split_compound_clauses(raw_text);
    if clauses.len() < 2 || clauses.len() > 4 {
        return None;
    }

    let mut actions = Vec::new();
    let mut summaries = Vec::new();

    for clause in &clauses {
        let c_norm = normalize_utterance(clause);
        if c_norm.is_empty() {
            return None;
        }
        let route = try_route_single_clause(
            clause,
            &c_norm,
            ui_elements,
            open_windows,
            memory,
            custom_tasks,
            false,
        )?;
        match route {
            InstantRoute::FocusOrOpen(req) => {
                let s = match req.url.as_deref() {
                    Some(u) => format!("Open {}", u),
                    None => format!("Focus {}", req.app),
                };
                summaries.push(s);
                actions.push(SwarmAction::FocusOrOpen {
                    app: req.app,
                    title_hint: req.title_hint,
                    url: req.url,
                    args: req.args,
                    launch_if_missing: req.launch_if_missing,
                });
                // Give the target window a brief settle beat before the next chained action.
                actions.push(SwarmAction::Wait {
                    duration_ms: 250,
                    label: Some("Wait".to_string()),
                });
            }
            InstantRoute::Actions {
                actions: step_actions,
                summary,
                ..
            } => {
                summaries.push(summary);
                actions.extend(step_actions);
            }
            _ => return None,
        }
    }

    // Trim trailing Wait if last clause was FocusOrOpen
    if matches!(actions.last(), Some(SwarmAction::Wait { .. })) {
        actions.pop();
    }

    if actions.is_empty() {
        return None;
    }
    Some(InstantRoute::Actions {
        actions,
        summary: summaries.join(" → "),
        uia_element_id: None,
    })
}

fn cache_repeatable_route(memory: &SessionMemory, route: &InstantRoute) {
    if matches!(
        route,
        InstantRoute::FocusOrOpen(_) | InstantRoute::Actions { .. }
    ) {
        if let Ok(serialized) = serde_json::to_string(route) {
            let _ = memory.remember(LAST_INSTANT_ROUTE_KEY, serialized);
        }
    }
}

fn try_match_repeat(norm: &str, memory: &SessionMemory) -> Option<InstantRoute> {
    let is_half = matches!(norm, "a little more" | "little more" | "a bit more");
    let is_full_repeat = matches!(
        norm,
        "again"
            | "do that again"
            | "do it again"
            | "repeat"
            | "repeat that"
            | "repeat last action"
            | "one more time"
    );
    if !is_half && !is_full_repeat {
        return None;
    }

    if let Some(raw_json) = memory.get_note(LAST_INSTANT_ROUTE_KEY) {
        if let Ok(mut prev) = serde_json::from_str::<InstantRoute>(&raw_json) {
            if is_half {
                if let InstantRoute::Actions {
                    ref mut actions,
                    ref mut summary,
                    ..
                } = prev
                {
                    for act in actions.iter_mut() {
                        if let SwarmAction::Scroll {
                            delta_y, delta_x, ..
                        } = act
                        {
                            if *delta_y != 0 {
                                let sign = delta_y.signum();
                                *delta_y = sign * ((*delta_y).abs() / 2).max(1);
                            }
                            if *delta_x != 0 {
                                let sign = delta_x.signum();
                                *delta_x = sign * ((*delta_x).abs() / 2).max(1);
                            }
                        }
                    }
                    *summary = format!("{summary} (a little more)");
                }
            }
            return Some(prev);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Voice Dictation / Field Typing
// ---------------------------------------------------------------------------

fn try_match_typing(raw_text: &str, norm: &str, ui_elements: &[UiElement]) -> Option<InstantRoute> {
    let prefix = ["type ", "write ", "dictate "]
        .into_iter()
        .find(|p| norm.starts_with(p))?;

    let cleaned_raw = clean_query_slice(raw_text);
    let lower_raw = cleaned_raw.to_ascii_lowercase();
    let start_idx = lower_raw.find(prefix).map(|i| i + prefix.len())?;
    let mut payload = cleaned_raw[start_idx..].trim().to_string();
    if payload.is_empty() {
        return None;
    }

    let mut press_enter = false;
    let lower_payload = payload.to_ascii_lowercase();
    for suffix in [" and press enter", " then press enter", " and hit enter", " then enter"] {
        if lower_payload.ends_with(suffix) {
            press_enter = true;
            payload.truncate(payload.len() - suffix.len());
            payload = payload.trim().to_string();
            break;
        }
    }
    if payload.is_empty() {
        return None;
    }

    // Optional target field: "type <text> in/into <field>"
    let lower_p = payload.to_ascii_lowercase();
    for sep in [" into ", " in "] {
        if let Some(pos) = lower_p.rfind(sep) {
            let text_part = payload[..pos].trim().trim_matches(|c| matches!(c, '"' | '\''));
            let field_part = payload[pos + sep.len()..].trim();
            let field_norm = normalize_utterance(field_part);
            if !text_part.is_empty() && !field_norm.is_empty() {
                if let Some(el) = fuzzy_find_uia_element(&field_norm, ui_elements, true) {
                    let summary = format!("Type in '{}'", el.name.trim());
                    return Some(InstantRoute::Actions {
                        actions: vec![SwarmAction::TypeText {
                            text: text_part.to_string(),
                            x: Some(el.norm_x as f32),
                            y: Some(el.norm_y as f32),
                            press_enter,
                            clear_first: false,
                            raw_px: false,
                            label: Some(summary.clone()),
                        }],
                        summary,
                        uia_element_id: None,
                    });
                }
            }
        }
    }

    let text = payload.trim_matches(|c| matches!(c, '"' | '\'')).to_string();
    let short: String = text.chars().take(28).collect();
    let summary = if press_enter {
        format!("Type '{short}' + Enter")
    } else {
        format!("Type '{short}'")
    };
    Some(InstantRoute::Actions {
        actions: vec![SwarmAction::TypeText {
            text,
            x: None,
            y: None,
            press_enter,
            clear_first: false,
            raw_px: false,
            label: Some(summary.clone()),
        }],
        summary,
        uia_element_id: None,
    })
}

// ---------------------------------------------------------------------------
// Live Open Window Switching
// ---------------------------------------------------------------------------

fn try_match_live_window_switch(norm: &str, open_windows: &[WindowInfo]) -> Option<InstantRoute> {
    if open_windows.is_empty() {
        return None;
    }
    let target = strip_any_prefix(norm, &["switch to ", "focus ", "bring up "])?;
    let target = target.strip_prefix("the ").unwrap_or(target).trim();
    if target.is_empty() || has_compound_clause(target) {
        return None;
    }

    let mut best: Option<(i32, &WindowInfo)> = None;
    for win in open_windows {
        let title_n = normalize_utterance(&win.title);
        let proc_n = normalize_utterance(win.process_name.strip_suffix(".exe").unwrap_or(&win.process_name));
        let score = score_label_match(target, &title_n).max(score_label_match(target, &proc_n));
        if score >= 62 {
            match best {
                Some((best_s, _)) if score <= best_s => {}
                _ => best = Some((score, win)),
            }
        }
    }

    let (_, win) = best?;
    let app = win
        .process_name
        .strip_suffix(".exe")
        .unwrap_or(&win.process_name)
        .to_string();
    Some(InstantRoute::FocusOrOpen(FocusOrOpenRequest {
        app,
        title_hint: Some(win.title.clone()),
        url: None,
        args: Vec::new(),
        launch_if_missing: false,
    }))
}

// ---------------------------------------------------------------------------
// Quick Tasks (YouTube / Chrome / GitHub / Custom) & App / URL Launch
// ---------------------------------------------------------------------------

fn preferred_browser_app(memory: &SessionMemory) -> String {
    let snap = memory.snapshot();
    if let Some(open_browser) = snap
        .opened_apps
        .iter()
        .rev()
        .find(|a| a.is_open && is_browser_app_key(&a.app_key))
    {
        return open_browser.app_key.clone();
    }
    "chrome".to_string()
}

fn strip_any_prefix<'a>(s: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    for p in prefixes {
        if let Some(rest) = s.strip_prefix(p) {
            return Some(rest.trim());
        }
    }
    None
}

fn try_match_quick_tasks_or_open(
    raw_text: &str,
    norm: &str,
    memory: &SessionMemory,
    custom_tasks: &[QuickTask],
    allow_search_with_and: bool,
) -> Option<InstantRoute> {
    let builtins = builtin_quick_tasks();
    let default_browser = preferred_browser_app(memory);

    let route_task = |task: &QuickTask, query: &str| -> Option<InstantRoute> {
        if let Some(resolved_url) = task.resolve_url(query) {
            let app = task
                .app_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| {
                    let k = normalize_app_key(s);
                    if is_browser_app_key(&k) {
                        default_browser.clone()
                    } else {
                        s.to_string()
                    }
                })
                .unwrap_or_else(|| default_browser.clone());
            return Some(InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app,
                title_hint: None,
                url: Some(resolved_url),
                args: Vec::new(),
                launch_if_missing: true,
            }));
        }
        if let Some(expanded) = task.resolve_prompt(query) {
            return Some(InstantRoute::QuickTaskPrompt {
                task_id: task.id.clone(),
                expanded_prompt: expanded,
            });
        }
        if let Some(ref app) = task.app_name {
            return Some(InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app: app.clone(),
                title_hint: None,
                url: None,
                args: Vec::new(),
                launch_if_missing: true,
            }));
        }
        None
    };

    let find_task_by_alias = |alias: &str| -> Option<QuickTask> {
        let a = alias.trim();
        if a.is_empty() {
            return None;
        }
        let mapped = match a {
            "yt" | "youtube" | "you tube" => "youtube",
            "google" | "chrome" | "google chrome" | "web" => "chrome",
            "gh" | "github" | "git hub" => "github",
            other => other,
        };
        if let Some(b) = builtins
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(mapped) || t.title.eq_ignore_ascii_case(mapped))
        {
            return Some(b.clone());
        }
        custom_tasks
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(a) || t.title.eq_ignore_ascii_case(a))
            .cloned()
    };

    if allow_search_with_and || !has_compound_clause(norm) {
        if let Some(after_search) =
            strip_any_prefix(norm, &["search on ", "search in ", "search "])
        {
            if let Some((target_part, query_part)) = after_search.split_once(" for ") {
                if let Some(task) = find_task_by_alias(target_part) {
                    let q = extract_original_tail(raw_text, query_part);
                    if !q.is_empty() {
                        return route_task(&task, &q);
                    }
                }
            }
            if let Some((query_part, target_part)) = after_search.rsplit_once(" on ") {
                if let Some(task) = find_task_by_alias(target_part) {
                    if !query_part.trim().is_empty() {
                        return route_task(&task, query_part.trim());
                    }
                }
            }
            if let Some((first_word, rest_query)) = after_search.split_once(' ') {
                if first_word != "for" {
                    if let Some(task) = find_task_by_alias(first_word) {
                        let q = extract_original_tail(raw_text, rest_query);
                        if !q.is_empty() {
                            return route_task(&task, &q);
                        }
                    }
                } else if !rest_query.trim().is_empty() {
                    let chrome_task = &builtins[1];
                    let q = extract_original_tail(raw_text, rest_query);
                    return route_task(chrome_task, &q);
                }
            }
        }

        if let Some(after_find) = strip_any_prefix(norm, &["find ", "look up ", "lookup "]) {
            if let Some((query_part, target_part)) = after_find.rsplit_once(" on ") {
                if let Some(task) = find_task_by_alias(target_part) {
                    if !query_part.trim().is_empty() {
                        return route_task(&task, query_part.trim());
                    }
                }
            }
        }
    }

    if !has_compound_clause(norm) {
        if let Some((head, tail)) = norm.split_once(' ') {
            let clean_tail = tail.strip_prefix("search ").unwrap_or(tail);
            let clean_tail = clean_tail.strip_prefix("for ").unwrap_or(clean_tail).trim();
            if !clean_tail.is_empty() {
                if matches!(head, "youtube" | "yt" | "github" | "gh" | "google") {
                    if let Some(task) = find_task_by_alias(head) {
                        let q = extract_original_tail(raw_text, clean_tail);
                        return route_task(&task, &q);
                    }
                }
                if let Some(custom) = custom_tasks.iter().find(|t| {
                    (t.id.eq_ignore_ascii_case(head) || t.title.eq_ignore_ascii_case(head))
                        && (t
                            .url
                            .as_deref()
                            .map(|u| u.contains("{query}"))
                            .unwrap_or(false)
                            || t.prompt_template
                                .as_deref()
                                .map(|p| p.contains("{query}"))
                                .unwrap_or(false))
                }) {
                    let q = extract_original_tail(raw_text, clean_tail);
                    return route_task(custom, &q);
                }
            }
        }
    }

    if has_compound_clause(norm) {
        return None;
    }

    if let Some(target) = strip_any_prefix(
        norm,
        &[
            "open ",
            "launch ",
            "focus ",
            "switch to ",
            "bring up ",
            "go to ",
            "goto ",
            "run ",
        ],
    ) {
        let target = target.strip_prefix("the ").unwrap_or(target).trim();
        if target.is_empty() {
            return None;
        }
        if matches!(target, "chrome" | "google chrome") {
            return Some(InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app: "chrome".to_string(),
                title_hint: None,
                url: None,
                args: Vec::new(),
                launch_if_missing: true,
            }));
        }
        if let Some(task) = find_task_by_alias(target) {
            return route_task(&task, "");
        }
        if let Some(url) = parse_probable_url(target) {
            return Some(InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app: default_browser,
                title_hint: None,
                url: Some(url),
                args: Vec::new(),
                launch_if_missing: true,
            }));
        }
        if let Some(canonical_app) = match_known_desktop_app(target) {
            return Some(InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app: canonical_app.to_string(),
                title_hint: None,
                url: None,
                args: Vec::new(),
                launch_if_missing: true,
            }));
        }
    }

    if let Some(custom) = custom_tasks
        .iter()
        .find(|t| t.id.eq_ignore_ascii_case(norm) || t.title.eq_ignore_ascii_case(norm))
    {
        return route_task(custom, "");
    }

    None
}

fn extract_original_tail(raw_text: &str, norm_tail: &str) -> String {
    let cleaned_raw = clean_query_slice(raw_text);
    if cleaned_raw.len() >= norm_tail.len() {
        let lower_raw = cleaned_raw.to_ascii_lowercase();
        if let Some(idx) = lower_raw.rfind(norm_tail) {
            return clean_query_slice(&cleaned_raw[idx..]);
        }
    }
    norm_tail.to_string()
}

fn parse_probable_url(target: &str) -> Option<String> {
    if target.contains(' ') {
        return None;
    }
    if target.starts_with("https://") || target.starts_with("http://") {
        return Some(target.to_string());
    }
    if target.ends_with(".exe") {
        return None;
    }
    let host_part = target.split('/').next().unwrap_or(target);
    if let Some((_, tld)) = host_part.rsplit_once('.') {
        if matches!(
            tld,
            "com"
                | "org"
                | "net"
                | "io"
                | "dev"
                | "ai"
                | "rs"
                | "app"
                | "gg"
                | "co"
                | "edu"
                | "gov"
                | "in"
                | "uk"
                | "me"
                | "xyz"
                | "tv"
        ) {
            return Some(format!("https://{target}"));
        }
    }
    None
}

fn match_known_desktop_app(target: &str) -> Option<&'static str> {
    match target {
        "chrome" | "google chrome" => Some("chrome"),
        "edge" | "microsoft edge" | "msedge" => Some("msedge"),
        "brave" | "brave browser" => Some("brave"),
        "firefox" | "mozilla firefox" => Some("firefox"),
        "fl studio" | "fl" | "fl64" | "flstudio" => Some("fl64"),
        "vscode" | "vs code" | "visual studio code" | "code" => Some("code"),
        "explorer" | "file explorer" | "files" => Some("explorer"),
        "terminal" | "windows terminal" | "wt" => Some("windowsterminal"),
        "powershell" | "pwsh" => Some("powershell"),
        "notepad" => Some("notepad"),
        "spotify" => Some("spotify"),
        "calculator" | "calc" => Some("calc"),
        "task manager" | "taskmgr" => Some("taskmgr"),
        "settings" => Some("ms-settings:"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Navigation, Window Management, Browser Tabs, Clipboard & Media Hotkeys
// ---------------------------------------------------------------------------

fn hotkey_route(keys: &[&str], summary: &str) -> InstantRoute {
    let vec_keys: Vec<String> = keys.iter().map(|s| (*s).to_string()).collect();
    InstantRoute::Actions {
        actions: vec![SwarmAction::Hotkey {
            keys: vec_keys,
            label: Some(summary.to_string()),
        }],
        summary: summary.to_string(),
        uia_element_id: None,
    }
}

fn keypress_route(key: &str, repeat: u32, summary: &str) -> InstantRoute {
    InstantRoute::Actions {
        actions: vec![SwarmAction::KeyPress {
            key: key.to_string(),
            repeat: repeat.max(1),
            label: Some(summary.to_string()),
        }],
        summary: summary.to_string(),
        uia_element_id: None,
    }
}

fn scroll_route(delta_y: i32, delta_x: i32, summary: &str) -> InstantRoute {
    InstantRoute::Actions {
        actions: vec![SwarmAction::Scroll {
            x: None,
            y: None,
            delta_y,
            delta_x,
            raw_px: false,
            label: Some(summary.to_string()),
        }],
        summary: summary.to_string(),
        uia_element_id: None,
    }
}

fn try_match_navigation_and_hotkeys(norm: &str) -> Option<InstantRoute> {
    if let Some(rest) = norm.strip_prefix("scroll down") {
        let notches = parse_scroll_amount(rest.trim(), 5)?;
        return Some(scroll_route(-notches, 0, "Scroll Down"));
    }
    if let Some(rest) = norm.strip_prefix("scroll up") {
        let notches = parse_scroll_amount(rest.trim(), 5)?;
        return Some(scroll_route(notches, 0, "Scroll Up"));
    }
    if let Some(rest) = norm.strip_prefix("scroll left") {
        let notches = parse_scroll_amount(rest.trim(), 5)?;
        return Some(scroll_route(0, -notches, "Scroll Left"));
    }
    if let Some(rest) = norm.strip_prefix("scroll right") {
        let notches = parse_scroll_amount(rest.trim(), 5)?;
        return Some(scroll_route(0, notches, "Scroll Right"));
    }

    match norm {
        // Window management
        "minimize" | "minimize window" => Some(hotkey_route(&["win", "down"], "Minimize Window")),
        "maximize" | "maximize window" => Some(hotkey_route(&["win", "up"], "Maximize Window")),
        "snap left" | "move window left" => Some(hotkey_route(&["win", "left"], "Snap Left")),
        "snap right" | "move window right" => Some(hotkey_route(&["win", "right"], "Snap Right")),
        "show desktop" | "hide windows" => Some(hotkey_route(&["win", "d"], "Show Desktop")),

        // Page & boundary navigation
        "page down" | "next page" | "pgdn" => Some(keypress_route("pagedown", 1, "Page Down")),
        "page up" | "previous page" | "prev page" | "pgup" => {
            Some(keypress_route("pageup", 1, "Page Up"))
        }
        "scroll to top" | "go to top" | "top of page" => {
            Some(hotkey_route(&["ctrl", "home"], "Top of Page"))
        }
        "scroll to bottom" | "go to bottom" | "bottom of page" => {
            Some(hotkey_route(&["ctrl", "end"], "Bottom of Page"))
        }

        // Zoom
        "zoom in" | "bigger" | "increase zoom" => Some(hotkey_route(&["ctrl", "+"], "Zoom In")),
        "zoom out" | "smaller" | "decrease zoom" => Some(hotkey_route(&["ctrl", "-"], "Zoom Out")),
        "reset zoom" | "actual size" | "zoom 100" => {
            Some(hotkey_route(&["ctrl", "0"], "Reset Zoom"))
        }

        // Browser & editor tabs / history
        "new tab" => Some(hotkey_route(&["ctrl", "t"], "New Tab")),
        "close tab" => Some(hotkey_route(&["ctrl", "w"], "Close Tab")),
        "next tab" | "switch tab" => Some(hotkey_route(&["ctrl", "tab"], "Next Tab")),
        "previous tab" | "prev tab" | "last tab" => {
            Some(hotkey_route(&["ctrl", "shift", "tab"], "Previous Tab"))
        }
        "reopen tab" | "restore tab" => Some(hotkey_route(&["ctrl", "shift", "t"], "Reopen Tab")),
        "go back" | "back" | "navigate back" => Some(hotkey_route(&["alt", "left"], "Go Back")),
        "go forward" | "forward" | "navigate forward" => {
            Some(hotkey_route(&["alt", "right"], "Go Forward"))
        }
        "reload" | "refresh" | "refresh page" | "reload page" => {
            Some(hotkey_route(&["ctrl", "r"], "Reload"))
        }
        "address bar" | "focus address bar" | "focus url" => {
            Some(hotkey_route(&["ctrl", "l"], "Address Bar"))
        }

        // Clipboard & universal editing
        "copy" | "copy that" | "copy selection" => Some(hotkey_route(&["ctrl", "c"], "Copy")),
        "paste" | "paste here" | "paste that" => Some(hotkey_route(&["ctrl", "v"], "Paste")),
        "cut" | "cut selection" => Some(hotkey_route(&["ctrl", "x"], "Cut")),
        "select all" => Some(hotkey_route(&["ctrl", "a"], "Select All")),
        "undo" | "undo that" => Some(hotkey_route(&["ctrl", "z"], "Undo")),
        "redo" | "redo that" => Some(hotkey_route(&["ctrl", "y"], "Redo")),
        "save" | "save file" => Some(hotkey_route(&["ctrl", "s"], "Save")),
        "find" | "find on page" => Some(hotkey_route(&["ctrl", "f"], "Find")),

        // Direct keys
        "press enter" | "hit enter" | "enter" => Some(keypress_route("enter", 1, "Press Enter")),
        "press escape" | "hit escape" | "escape" => {
            Some(keypress_route("escape", 1, "Press Escape"))
        }
        "press space" | "hit space" | "spacebar" => {
            Some(keypress_route("space", 1, "Press Space"))
        }
        "press tab" | "tab" => Some(keypress_route("tab", 1, "Press Tab")),
        "backspace" | "press backspace" => Some(keypress_route("backspace", 1, "Backspace")),
        "delete" | "press delete" => Some(keypress_route("delete", 1, "Delete")),

        // Media transport
        "play"
        | "pause"
        | "play pause"
        | "play/pause"
        | "toggle play"
        | "resume"
        | "resume playback"
        | "pause music"
        | "pause video" => Some(keypress_route("play_pause", 1, "Play / Pause")),
        "next track" | "next song" | "skip track" => {
            Some(keypress_route("nexttrack", 1, "Next Track"))
        }
        "previous track" | "prev track" | "previous song" => {
            Some(keypress_route("prevtrack", 1, "Previous Track"))
        }
        "mute" | "unmute" | "toggle mute" => Some(keypress_route("volume_mute", 1, "Toggle Mute")),
        "volume up" | "louder" => Some(keypress_route("volume_up", 2, "Volume Up")),
        "volume down" | "quieter" => Some(keypress_route("volume_down", 2, "Volume Down")),

        _ => None,
    }
}

fn parse_scroll_amount(modifier: &str, default_notches: i32) -> Option<i32> {
    if modifier.is_empty() {
        return Some(default_notches);
    }
    match modifier {
        "a bit" | "a little" | "slightly" | "slowly" => Some(2),
        "a lot" | "fast" | "more" | "page" => Some(12),
        "half page" => Some(6),
        num_str => {
            let clean = num_str
                .strip_suffix(" lines")
                .or_else(|| num_str.strip_suffix(" notches"))
                .or_else(|| num_str.strip_suffix(" clicks"))
                .or_else(|| num_str.strip_suffix(" times"))
                .unwrap_or(num_str)
                .trim();
            clean
                .parse::<i32>()
                .ok()
                .filter(|&n| (1..=50).contains(&n))
        }
    }
}

// ---------------------------------------------------------------------------
// Fuzzy-Scored UIA Matching (Click / Double-Click / Right-Click / Annotate)
// ---------------------------------------------------------------------------

fn is_actionable_uia_control(control_type: &str) -> bool {
    let lower = control_type.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "button"
            | "hyperlink"
            | "link"
            | "tabitem"
            | "tab"
            | "menuitem"
            | "checkbox"
            | "radiobutton"
            | "splitbutton"
            | "listitem"
            | "treeitem"
            | "combobox"
            | "edit"
    ) || lower.contains("button")
        || lower.contains("link")
        || lower.contains("menu")
        || lower.contains("tab")
}

fn normalize_uia_label(raw: &str) -> String {
    let base = match raw.find(" (") {
        Some(idx) if raw.ends_with(')') => &raw[..idx],
        _ => raw,
    };
    normalize_utterance(base)
}

fn score_label_match(target: &str, candidate: &str) -> i32 {
    if target.is_empty() || candidate.is_empty() {
        return 0;
    }
    if candidate == target {
        return 100;
    }
    if candidate.starts_with(target) {
        return 85;
    }
    if candidate.split(' ').any(|w| w == target) {
        return 78;
    }
    if target.len() >= 3 && candidate.contains(target) {
        return 62;
    }
    0
}

fn fuzzy_find_uia_element<'a>(
    raw_target: &str,
    ui_elements: &'a [UiElement],
    require_enabled: bool,
) -> Option<&'a UiElement> {
    if ui_elements.is_empty() || raw_target.is_empty() {
        return None;
    }
    let target = raw_target
        .strip_prefix("the ")
        .unwrap_or(raw_target)
        .trim();
    let target = target
        .strip_suffix(" button")
        .or_else(|| target.strip_suffix(" tab"))
        .or_else(|| target.strip_suffix(" link"))
        .or_else(|| target.strip_suffix(" field"))
        .or_else(|| target.strip_suffix(" box"))
        .or_else(|| target.strip_suffix(" item"))
        .unwrap_or(target)
        .trim();
    if target.is_empty() {
        return None;
    }

    let mut best_score = 0i32;
    let mut second_score = 0i32;
    let mut best_el: Option<&UiElement> = None;

    for el in ui_elements {
        if (require_enabled && !el.is_enabled)
            || el.name.trim().is_empty()
            || el.norm_x > 999
            || el.norm_y > 999
        {
            continue;
        }
        let full_norm = normalize_utterance(&el.name);
        let stripped_norm = normalize_uia_label(&el.name);
        let base = score_label_match(target, &full_norm)
            .max(score_label_match(target, &stripped_norm));
        if base < 62 {
            continue;
        }
        let actionable_bonus = if is_actionable_uia_control(&el.control_type) {
            8
        } else {
            0
        };
        let score = base + actionable_bonus;
        if score > best_score {
            second_score = best_score;
            best_score = score;
            best_el = Some(el);
        } else if score > second_score {
            second_score = score;
        }
    }

    // Fail closed whenever the best match is too weak or ties/nearly ties a duplicate control.
    if best_score >= 62 && best_score >= second_score + 8 {
        best_el
    } else {
        None
    }
}

fn try_match_uia_annotate(norm: &str, ui_elements: &[UiElement]) -> Option<InstantRoute> {
    let target = strip_any_prefix(
        norm,
        &["where is ", "point to ", "show me ", "highlight "],
    )?;
    let el = fuzzy_find_uia_element(target, ui_elements, false)?;
    let summary = format!("Pointing to '{}'", el.name.trim());
    Some(InstantRoute::Annotate {
        marks: vec![AnnotationMark {
            id: format!("ann-{}", el.id),
            kind: AnnotationKind::Ring,
            x: el.norm_x as f32,
            y: el.norm_y as f32,
            w: 44.0,
            h: 44.0,
            text: el.name.trim().to_string(),
            color_hex: "#38BDF8".to_string(),
            ttl_ms: 2800,
            raw_px: false,
        }],
        summary,
    })
}

fn try_match_uia_pointer_action(norm: &str, ui_elements: &[UiElement]) -> Option<InstantRoute> {
    let (kind, raw_target) = if let Some(t) =
        strip_any_prefix(norm, &["double click on ", "double click ", "double-click "])
    {
        ("double", t)
    } else if let Some(t) =
        strip_any_prefix(norm, &["right click on ", "right click ", "right-click "])
    {
        ("right", t)
    } else if let Some(t) = strip_any_prefix(
        norm,
        &["click on ", "click ", "press ", "tap ", "select "],
    ) {
        ("click", t)
    } else {
        return None;
    };

    let chosen = fuzzy_find_uia_element(raw_target, ui_elements, true)?;
    let (action, summary, el_id) = match kind {
        "double" => {
            let s = format!("Double-click '{}'", chosen.name.trim());
            (
                SwarmAction::DoubleClick {
                    x: chosen.norm_x as f32,
                    y: chosen.norm_y as f32,
                    raw_px: false,
                    label: Some(s.clone()),
                },
                s,
                None,
            )
        }
        "right" => {
            let s = format!("Right-click '{}'", chosen.name.trim());
            (
                SwarmAction::RightClick {
                    x: chosen.norm_x as f32,
                    y: chosen.norm_y as f32,
                    raw_px: false,
                    label: Some(s.clone()),
                },
                s,
                None,
            )
        }
        _ => {
            let s = format!("Click '{}'", chosen.name.trim());
            (
                SwarmAction::Click {
                    x: chosen.norm_x as f32,
                    y: chosen.norm_y as f32,
                    raw_px: false,
                    label: Some(s.clone()),
                },
                s,
                Some(chosen.id),
            )
        }
    };

    Some(InstantRoute::Actions {
        actions: vec![action],
        summary,
        uia_element_id: el_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::input::vk_from_name;
    use crate::protocol::ScreenRect;
    use std::time::Instant;

    fn sample_button(id: usize, name: &str, control_type: &str, norm_x: u16, norm_y: u16) -> UiElement {
        UiElement {
            id,
            name: name.to_string(),
            control_type: control_type.to_string(),
            automation_id: String::new(),
            value: None,
            norm_x,
            norm_y,
            rect: ScreenRect {
                left: 100,
                top: 100,
                right: 180,
                bottom: 132,
            },
            is_enabled: true,
            is_focused: false,
            window_title: "Test App".to_string(),
        }
    }

    #[test]
    fn multilingual_stop_commands_match_without_false_positives() {
        for kill_word in [
            "stop",
            "STOP!",
            "cancel",
            "abort",
            "halt",
            "ruk jao",
            "Ruk Jao!",
            "bas",
            "bas karo",
            "arrete",
            "arrête!",
            "stopp",
            "please stop now",
            "aether stop",
            "रुको",
            "停止",
        ] {
            assert!(
                is_stop_command(kill_word),
                "Expected '{kill_word}' to be recognized as stop command"
            );
        }

        for non_stop in [
            "click Cancel",
            "press Stop",
            "search youtube for don't stop me now",
            "open bus stop schedule",
            "",
        ] {
            assert!(
                !is_stop_command(non_stop),
                "Expected '{non_stop}' NOT to trigger stop command"
            );
        }
    }

    #[test]
    fn routes_youtube_chrome_github_and_custom_quick_tasks() {
        let mem = SessionMemory::new();
        let custom = vec![QuickTask {
            id: "crates".to_string(),
            title: "Crates".to_string(),
            subtitle: "Search crates.io".to_string(),
            icon: "custom".to_string(),
            url: Some("https://crates.io/search?q={query}".to_string()),
            prompt_template: None,
            app_name: Some("chrome".to_string()),
            builtin: false,
        }];

        let yt = try_route_instant("search youtube for lofi beats", &[], &mem, &custom).unwrap();
        assert_eq!(
            yt,
            InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app: "chrome".to_string(),
                title_hint: None,
                url: Some("https://www.youtube.com/results?search_query=lofi+beats".to_string()),
                args: Vec::new(),
                launch_if_missing: true,
            })
        );

        let ch = try_route_instant("open chrome", &[], &mem, &custom).unwrap();
        assert_eq!(
            ch,
            InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app: "chrome".to_string(),
                title_hint: None,
                url: None,
                args: Vec::new(),
                launch_if_missing: true,
            })
        );

        let gh = try_route_instant("github rust mcp", &[], &mem, &custom).unwrap();
        assert_eq!(
            gh,
            InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app: "chrome".to_string(),
                title_hint: None,
                url: Some("https://github.com/search?q=rust+mcp".to_string()),
                args: Vec::new(),
                launch_if_missing: true,
            })
        );

        let cr = try_route_instant("crates tiny-skia", &[], &mem, &custom).unwrap();
        assert_eq!(
            cr,
            InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app: "chrome".to_string(),
                title_hint: None,
                url: Some("https://crates.io/search?q=tiny-skia".to_string()),
                args: Vec::new(),
                launch_if_missing: true,
            })
        );

        // Agentic compound prompt must return None for Antigravity reasoning
        assert!(
            try_route_instant(
                "open chrome and summarize my top 3 unread emails into notepad",
                &[],
                &mem,
                &custom
            )
            .is_none()
        );
    }

    #[test]
    fn routes_hotkeys_window_actions_and_verifies_every_vk_code() {
        let mem = SessionMemory::new();
        let utterances = [
            "scroll down",
            "scroll up 8",
            "minimize",
            "maximize window",
            "snap left",
            "snap right",
            "show desktop",
            "close tab",
            "page down",
            "page up",
            "zoom in",
            "zoom out",
            "next tab",
            "previous tab",
            "go back",
            "go forward",
            "copy",
            "paste",
            "undo",
            "redo",
            "press tab",
            "backspace",
            "delete",
            "play pause",
        ];

        for u in utterances {
            let route = try_route_instant(u, &[], &mem, &[])
                .unwrap_or_else(|| panic!("Expected instant route for '{u}'"));
            if let InstantRoute::Actions { actions, .. } = route {
                for act in actions {
                    match act {
                        SwarmAction::Hotkey { keys, .. } => {
                            for k in keys {
                                assert!(
                                    vk_from_name(&k).is_some(),
                                    "Invalid Win32 VK name '{k}' emitted for '{u}'"
                                );
                            }
                        }
                        SwarmAction::KeyPress { key, .. } => {
                            assert!(
                                vk_from_name(&key).is_some(),
                                "Invalid Win32 VK name '{key}' emitted for '{u}'"
                            );
                        }
                        SwarmAction::Scroll { delta_y, .. } => {
                            if u.starts_with("scroll down") {
                                assert!(delta_y < 0);
                            } else {
                                assert!(delta_y > 0);
                            }
                        }
                        other => panic!("Unexpected SwarmAction {other:?}"),
                    }
                }
            } else {
                panic!("Expected InstantRoute::Actions for '{u}'");
            }
        }
    }

    #[test]
    fn fuzzy_uia_click_annotate_typing_and_compound_chaining() {
        let mem = SessionMemory::new();
        let elements = vec![
            sample_button(1, "Save Changes (Ctrl+S)", "Button", 120, 80),
            sample_button(2, "Submit", "Button", 640, 720),
            sample_button(3, "Delete", "Button", 800, 310),
            sample_button(4, "Delete", "Button", 800, 410),
            sample_button(5, "Search box", "Edit", 400, 60),
        ];

        // Unique fuzzy prefix match ("click Save")
        if let Some(InstantRoute::Actions { uia_element_id, .. }) =
            try_route_instant("click Save", &elements, &mem, &[])
        {
            assert_eq!(uia_element_id, Some(1));
        } else {
            panic!("Expected fuzzy UIA click for 'click Save'");
        }

        // Ambiguous duplicate ("click Delete") fails closed
        assert!(try_route_instant("click Delete", &elements, &mem, &[]).is_none());

        // "where is Submit" -> Annotate ring without stealing mouse
        match try_route_instant("where is Submit", &elements, &mem, &[]) {
            Some(InstantRoute::Annotate { marks, .. }) => {
                assert_eq!(marks.len(), 1);
                assert_eq!(marks[0].kind, AnnotationKind::Ring);
                assert_eq!(marks[0].x, 640.0);
            }
            other => panic!("Expected Annotate route, got {other:?}"),
        }

        // Voice dictation with Enter
        match try_route_instant("type hello world and press enter", &elements, &mem, &[]) {
            Some(InstantRoute::Actions { actions, .. }) => match &actions[0] {
                SwarmAction::TypeText { text, press_enter, .. } => {
                    assert_eq!(text, "hello world");
                    assert!(*press_enter);
                }
                other => panic!("Expected TypeText, got {other:?}"),
            },
            other => panic!("Expected typing route, got {other:?}"),
        }

        // Safe compound chain: "open youtube and scroll down"
        match try_route_instant("open youtube and scroll down", &elements, &mem, &[]) {
            Some(InstantRoute::Actions { actions, .. }) => {
                assert_eq!(actions.len(), 3); // FocusOrOpen + 250ms Wait + Scroll
                assert!(matches!(actions[0], SwarmAction::FocusOrOpen { .. }));
                assert!(matches!(actions[1], SwarmAction::Wait { duration_ms: 250, .. }));
                assert!(matches!(actions[2], SwarmAction::Scroll { delta_y: -5, .. }));
            }
            other => panic!("Expected compound route, got {other:?}"),
        }
    }

    #[test]
    fn live_window_switch_matches_open_window_title() {
        let mem = SessionMemory::new();
        let windows = vec![WindowInfo {
            hwnd: 42,
            pid: 900,
            process_name: "Code.exe".to_string(),
            title: "aether-desktop - Visual Studio Code".to_string(),
            class_name: "Chrome_WidgetWin_1".to_string(),
            is_foreground: false,
            is_minimized: false,
            is_maximized: false,
            rect: ScreenRect::default(),
            norm_center: [500, 500],
        }];
        match try_route_instant_with_windows("switch to visual studio", &[], &windows, &mem, &[]) {
            Some(InstantRoute::FocusOrOpen(req)) => {
                assert_eq!(req.app, "Code");
                assert!(!req.launch_if_missing);
            }
            other => panic!("Expected live window switch, got {other:?}"),
        }
    }

    #[test]
    fn repeat_again_and_a_little_more_replay_and_scale_last_action() {
        let mem = SessionMemory::new();
        let first = try_route_instant("scroll down 6", &[], &mem, &[]).unwrap();
        let again = try_route_instant("do that again", &[], &mem, &[]).unwrap();
        assert_eq!(again, first);

        let half = try_route_instant("a little more", &[], &mem, &[]).unwrap();
        if let InstantRoute::Actions { actions, .. } = half {
            assert_eq!(
                actions[0],
                SwarmAction::Scroll {
                    x: None,
                    y: None,
                    delta_y: -3,
                    delta_x: 0,
                    raw_px: false,
                    label: Some("Scroll Down".to_string()),
                }
            );
        } else {
            panic!("Expected scaled scroll route");
        }
    }

    #[test]
    fn instant_router_executes_under_10ms_budget() {
        let mem = SessionMemory::new();
        let elements = vec![
            sample_button(1, "Save", "Button", 120, 80),
            sample_button(2, "Submit", "Button", 640, 720),
        ];

        let t0 = Instant::now();
        for _ in 0..200 {
            assert!(try_route_instant("search youtube for lofi beats", &elements, &mem, &[]).is_some());
            assert!(try_route_instant("click Submit", &elements, &mem, &[]).is_some());
            assert!(try_route_instant("next tab", &elements, &mem, &[]).is_some());
            assert!(try_route_instant("ruk jao", &elements, &mem, &[]).is_some());
        }
        let elapsed = t0.elapsed();
        assert!(
            elapsed.as_millis() < 150,
            "Instant router took too long for 800 calls: {elapsed:?}"
        );
    }
}
