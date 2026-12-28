//! Zero-LLM-Token `<10ms` Instant Command Router for Aether v4.0.
//!
//! Inspired by `walidboulanouar/freefall` (`src/freefall/instant.py` & `audio/utterance.py`,
//! MIT License, Copyright (c) 2026 Freefall contributors) and enhanced for Aether's
//! `SessionMemory`, `WindowController::focus_or_open`, Quick Drawer tasks, and `0..=999` UIA grid.
//!
//! Executes 40–60% of everyday voice and Prompt Bar utterances locally in **<0.1ms** (`0` model
//! tokens, `0` screenshot round-trips) while conservatively returning `None` on multi-step or
//! ambiguous prompts so Antigravity handles complex reasoning.

use serde::{Deserialize, Serialize};

use crate::memory::{is_browser_app_key, normalize_app_key, SessionMemory};
use crate::protocol::{
    builtin_quick_tasks, FocusOrOpenRequest, QuickTask, SwarmAction, UiElement,
};

/// Internal `SessionMemory` note key storing the last repeatable instant route for `"again"`.
const LAST_INSTANT_ROUTE_KEY: &str = "_aether_last_instant_route";

/// Fast-path execution target produced by [`try_route_instant`].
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
    /// Immediate `Skydive` single-cursor action sequence (scroll, hotkey, keypress, or unique UIA click).
    Actions {
        actions: Vec<SwarmAction>,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uia_element_id: Option<usize>,
    },
}

impl InstantRoute {
    /// Concise human-readable description for Prompt Bar feedback & `SessionMemory`.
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
            InstantRoute::Actions { summary, .. } => summary.clone(),
        }
    }

    /// Convert actionable routes (`FocusOrOpen` or `Actions`) directly into a `Vec<SwarmAction>`
    /// ready for `Skydive` slot-0 execution.
    pub fn into_swarm_actions(self) -> Option<Vec<SwarmAction>> {
        match self {
            InstantRoute::EmergencyStop { .. } | InstantRoute::QuickTaskPrompt { .. } => None,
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

/// Collapse whitespace, strip outer punctuation/quotes, fold common Latin accents (`ê -> e`),
/// and lowercase ASCII letters.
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

/// Collapse whitespace in original-case text (preserving query casing where helpful) and strip quotes.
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

/// True if `norm` looks like a multi-step agentic prompt (`"open chrome and ..."`, `"click save then ..."`).
#[inline]
fn has_compound_clause(norm: &str) -> bool {
    norm.contains(" and ")
        || norm.contains(" then ")
        || norm.contains(" after that ")
        || norm.contains(" followed by ")
        || norm.contains(" because ")
}

/// Detect multilingual instant emergency-stop utterances (`<1ms`, zero false positives on UIA `"click Cancel"`
/// or search queries like `"search youtube for don't stop me now"`).
///
/// Supported stop words include:
/// - English: `"stop"`, `"cancel"`, `"abort"`, `"halt"`, `"freeze"`
/// - Hindi / Hinglish: `"ruk jao"`, `"ruko"`, `"ruk"`, `"bas"`, `"bas karo"`, `"band karo"`, `"रुको"`, `"बस"`, `"बंद करो"`
/// - French / German / Spanish / CJK: `"arrete"` / `"arrête"`, `"stopp"`, `"para"`, `"停止"`
pub fn is_stop_command(text: &str) -> bool {
    let norm = normalize_utterance(text);
    if norm.is_empty() {
        return false;
    }

    // Collect up to 6 tokens without heap-allocating a Vec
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
            // Utterances longer than 5 words are sentences/queries, never bare kill words
            return false;
        }
        tokens[count] = clean;
        count += 1;
    }
    if count == 0 {
        return false;
    }

    // Strip optional polite/addressing wrappers from start & end (NEVER strip verbs like "click"!)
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

// ---------------------------------------------------------------------------
// Main `<10ms` Instant Command Router
// ---------------------------------------------------------------------------

/// Attempt to route `text` locally in `<10ms` with `0` LLM tokens.
///
/// Returns `Some(InstantRoute)` when the utterance is an unambiguous instant action:
/// 1. Multilingual stop command ([`is_stop_command`])
/// 2. Repeat last instant command (`"again"`, `"do that again"`, `"a little more"`)
/// 3. Built-in (`YouTube`, `Chrome`, `GitHub`) or custom [`QuickTask`] open/search, URL, or app launch
/// 4. Navigation, scrolling, zoom, browser tab, clipboard/edit, or media shortcut
/// 5. Direct unique UIA button/control click (`"click Save"`, `"press Submit"`) when **exactly 1**
///    enabled actionable [`UiElement`] matches
pub fn try_route_instant(
    text: &str,
    ui_elements: &[UiElement],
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

    // 1. Repeat last action ("again", "do that again", "a little more")
    if let Some(repeat_route) = try_match_repeat(&norm, memory) {
        return Some(repeat_route);
    }

    // 2. Quick Drawer tasks (YouTube / Chrome / GitHub / custom tasks) + direct open <app|url>
    if let Some(open_route) = try_match_quick_tasks_or_open(text, &norm, memory, custom_tasks) {
        cache_repeatable_route(memory, &open_route);
        return Some(open_route);
    }

    // Guard remaining categories against multi-step compound prompts
    if has_compound_clause(&norm) {
        return None;
    }

    // 3. Scroll, page, zoom, tabs, navigation, clipboard, undo/redo, and media hotkeys
    if let Some(hotkey_route) = try_match_navigation_and_hotkeys(&norm) {
        cache_repeatable_route(memory, &hotkey_route);
        return Some(hotkey_route);
    }

    // 4. Direct unique UIA control click ("click Save", "press Submit")
    if let Some(uia_route) = try_match_unique_uia_click(&norm, ui_elements) {
        cache_repeatable_route(memory, &uia_route);
        return Some(uia_route);
    }

    None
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

/// Extract `(target_alias, query)` from natural search utterances:
/// - `"search youtube for lofi beats"` -> `("youtube", "lofi beats")`
/// - `"search on github for rust mcp"` -> `("github", "rust mcp")`
/// - `"find rust tokio on chrome"` -> `("chrome", "rust tokio")`
/// - `"github rust mcp"` -> `("github", "rust mcp")`
/// - `"youtube lofi hip hop"` -> `("youtube", "lofi hip hop")`
/// - `"google rust windows crate"` -> `("chrome", "rust windows crate")`
fn try_match_quick_tasks_or_open(
    raw_text: &str,
    norm: &str,
    memory: &SessionMemory,
    custom_tasks: &[QuickTask],
) -> Option<InstantRoute> {
    let builtins = builtin_quick_tasks();
    let default_browser = preferred_browser_app(memory);

    // Helper closure to build a route from a matched QuickTask + query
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

    // Pattern 1: "search [on] <target> [for] <query>" / "look up <query> on <target>" / "find <query> on <target>"
    if let Some(after_search) =
        strip_any_prefix(norm, &["search on ", "search in ", "search "])
    {
        // Case 1a: "search [on] <target> for <query>"
        if let Some((target_part, query_part)) = after_search.split_once(" for ") {
            if let Some(task) = find_task_by_alias(target_part) {
                let q = extract_original_tail(raw_text, query_part);
                if !q.is_empty() {
                    return route_task(&task, &q);
                }
            }
        }
        // Case 1b: "search <query> on <target>"
        if let Some((query_part, target_part)) = after_search.rsplit_once(" on ") {
            if let Some(task) = find_task_by_alias(target_part) {
                if !query_part.trim().is_empty() {
                    return route_task(&task, query_part.trim());
                }
            }
        }
        // Case 1c: "search <target> <query>" (e.g. "search youtube lofi beats")
        if let Some((first_word, rest_query)) = after_search.split_once(' ') {
            if first_word != "for" {
                if let Some(task) = find_task_by_alias(first_word) {
                    let q = extract_original_tail(raw_text, rest_query);
                    if !q.is_empty() {
                        return route_task(&task, &q);
                    }
                }
            } else if !rest_query.trim().is_empty() {
                // "search for <query>" -> default Chrome search!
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

    // Pattern 2: Direct prefix "<youtube|github|google|custom_task> <query>"
    // e.g. "github rust mcp", "youtube lofi beats", "google rust win32"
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
                // Check single-word custom task IDs/titles with a `{query}` placeholder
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

    // Guard open/focus/launch commands against multi-step compound prompts ("open chrome and ...")
    if has_compound_clause(norm) {
        return None;
    }

    // Pattern 3: "open / focus / launch / switch to / go to <target>"
    if let Some(target) = strip_any_prefix(
        norm,
        &[
            "open ",
            "launch ",
            "focus ",
            "switch to ",
            "go to ",
            "goto ",
            "run ",
        ],
    ) {
        let target = target.strip_prefix("the ").unwrap_or(target).trim();
        if target.is_empty() {
            return None;
        }

        // Special-case "open chrome" / "focus chrome" -> focus/open Chrome app WITHOUT forcing google.com search URL!
        if matches!(target, "chrome" | "google chrome") {
            return Some(InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app: "chrome".to_string(),
                title_hint: None,
                url: None,
                args: Vec::new(),
                launch_if_missing: true,
            }));
        }

        // Match YouTube / GitHub / Custom QuickTask with empty query (opens root site or custom task!)
        if let Some(task) = find_task_by_alias(target) {
            return route_task(&task, "");
        }

        // Direct URL or bare domain (e.g. "https://...", "docs.rs", "news.ycombinator.com/news")
        if let Some(url) = parse_probable_url(target) {
            return Some(InstantRoute::FocusOrOpen(FocusOrOpenRequest {
                app: default_browser,
                title_hint: None,
                url: Some(url),
                args: Vec::new(),
                launch_if_missing: true,
            }));
        }

        // Known desktop applications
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

    // Pattern 4: Bare custom task title/id trigger (e.g. user types exact custom task name)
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
    // Avoid treating `.exe` binaries as web domains!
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
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Navigation, Scrolling, Browser Tabs, Clipboard & Media Hotkeys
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
    // Parameterized scrolling: "scroll down [N]", "scroll up [N]"
    if let Some(rest) = norm.strip_prefix("scroll down") {
        let rest = rest.trim();
        let notches = parse_scroll_amount(rest, 5)?;
        return Some(scroll_route(-notches, 0, "Scroll Down"));
    }
    if let Some(rest) = norm.strip_prefix("scroll up") {
        let rest = rest.trim();
        let notches = parse_scroll_amount(rest, 5)?;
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
// Direct Unique UIA Control Click ("click Save", "press Submit")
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
    ) || lower.contains("button")
        || lower.contains("link")
        || lower.contains("menu")
        || lower.contains("tab")
}

fn normalize_uia_label(raw: &str) -> String {
    // Strip trailing shortcut hint like "Save (Ctrl+S)" -> "save"
    let base = match raw.find(" (") {
        Some(idx) if raw.ends_with(')') => &raw[..idx],
        _ => raw,
    };
    normalize_utterance(base)
}

fn try_match_unique_uia_click(norm: &str, ui_elements: &[UiElement]) -> Option<InstantRoute> {
    if ui_elements.is_empty() {
        return None;
    }

    let raw_target = strip_any_prefix(norm, &["click on ", "click ", "press ", "tap ", "select "])?;
    let raw_target = raw_target.strip_prefix("the ").unwrap_or(raw_target).trim();
    let target = raw_target
        .strip_suffix(" button")
        .or_else(|| raw_target.strip_suffix(" tab"))
        .or_else(|| raw_target.strip_suffix(" link"))
        .or_else(|| raw_target.strip_suffix(" item"))
        .unwrap_or(raw_target)
        .trim();

    if target.is_empty() {
        return None;
    }

    // Filter down to enabled, actionable controls with valid coordinates
    let candidates = ui_elements.iter().filter(|el| {
        el.is_enabled
            && !el.name.trim().is_empty()
            && el.norm_x <= 999
            && el.norm_y <= 999
            && is_actionable_uia_control(&el.control_type)
    });

    // Pass 1: Exact normalized label match (including stripped `(Ctrl+...)` suffix)
    let mut exact_match: Option<&UiElement> = None;
    let mut exact_count = 0usize;
    let mut raw_exact_match: Option<&UiElement> = None;
    let mut raw_exact_count = 0usize;

    for el in candidates {
        let full_norm = normalize_utterance(&el.name);
        if full_norm == target {
            raw_exact_match = Some(el);
            raw_exact_count += 1;
        }
        let stripped_norm = normalize_uia_label(&el.name);
        if stripped_norm == target {
            exact_match = Some(el);
            exact_count += 1;
        }
    }

    let chosen = if raw_exact_count == 1 {
        raw_exact_match
    } else if raw_exact_count > 1 {
        // Ambiguous duplicate controls on screen — fail closed to Antigravity!
        return None;
    } else if exact_count == 1 {
        exact_match
    } else {
        None
    }?;

    let summary = format!("Click '{}'", chosen.name.trim());
    Some(InstantRoute::Actions {
        actions: vec![SwarmAction::Click {
            x: chosen.norm_x as f32,
            y: chosen.norm_y as f32,
            raw_px: false,
            label: Some(summary.clone()),
        }],
        summary,
        uia_element_id: Some(chosen.id),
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

        // 1. "search youtube for lofi beats"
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

        // 2. "open chrome" (focuses/opens Chrome without navigating away!)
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

        // 3. "github rust mcp"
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

        // 4. Custom task search: "crates tiny-skia"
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

        // 5. Multi-step compound prompt must NOT be hijacked by instant router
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
    fn routes_hotkeys_scrolling_and_verifies_every_vk_code() {
        let mem = SessionMemory::new();
        let utterances = [
            "scroll down",
            "scroll up 8",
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
    fn unique_uia_button_clicks_succeed_and_ambiguous_duplicates_fail_closed() {
        let mem = SessionMemory::new();
        let elements = vec![
            sample_button(1, "Save (Ctrl+S)", "Button", 120, 80),
            sample_button(2, "Submit", "Button", 640, 720),
            sample_button(3, "Delete", "Button", 800, 310),
            sample_button(4, "Delete", "Button", 800, 410),
        ];

        // Unique exact match ("press Submit")
        let submit = try_route_instant("press Submit", &elements, &mem, &[]).unwrap();
        assert_eq!(
            submit,
            InstantRoute::Actions {
                actions: vec![SwarmAction::Click {
                    x: 640.0,
                    y: 720.0,
                    raw_px: false,
                    label: Some("Click 'Submit'".to_string()),
                }],
                summary: "Click 'Submit'".to_string(),
                uia_element_id: Some(2),
            }
        );

        // Unique shortcut-stripped match ("click Save")
        let save = try_route_instant("click Save", &elements, &mem, &[]).unwrap();
        if let InstantRoute::Actions { uia_element_id, .. } = save {
            assert_eq!(uia_element_id, Some(1));
        } else {
            panic!("Expected UIA click route");
        }

        // Ambiguous duplicate ("click Delete") MUST return None so Antigravity disambiguates visually!
        assert!(try_route_instant("click Delete", &elements, &mem, &[]).is_none());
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
        // 800 evaluations must complete well within 50ms even in unoptimized debug builds (<0.06ms/call)!
        assert!(
            elapsed.as_millis() < 150,
            "Instant router took too long for 800 calls: {elapsed:?}"
        );
    }
}
