//! The board: Claude Duet's tasks as cards in five columns, at
//! `orbit://board`.
//!
//! Duet's sync writes `~/.hale/board/board.json`, which says where every task
//! stands, and a task may write a card of its own into `~/.hale/board/cards/`
//! with what only it knows: the step it is on, what it has to ask, its links.
//! Any program on the Mac could have written either, so nothing in them is
//! taken on trust. A file too big is not read, strings are cut to size,
//! fields this does not know are dropped, and a link is kept only if it is a
//! plain https address or Duet's own `aibo://task/` one. The page is told
//! which kinds of link a card has, never the addresses: to open one, the
//! browser reads the files again and looks it up itself.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{json, Map, Value};

/// The most a file of the board's may be. Anything bigger is not read.
const MAX_FILE: u64 = 512 * 1024;
/// The most cards the board holds, the sync's first.
const MAX_CARDS: usize = 300;
/// The most names looked at in `cards/`. Of those, the first [`MAX_CARDS`]
/// by name are read.
const MAX_LISTED: usize = 2000;
const MAX_TITLE: usize = 200;
/// A step, or a question for the person: one line.
const MAX_LINE: usize = 300;
/// Ids, a project's name and the like.
const MAX_NAME: usize = 200;
/// A card's pages past these are dropped.
const MAX_PAGES: usize = 5;
/// Longer than this is no link anyone meant. Chrome stops at the same place.
const MAX_URL: usize = 2048;
/// Duet's ids are short; this is far past any of them.
const MAX_DUET_ID: usize = 128;
/// How long a finished task stays in Done.
const DONE_FOR: i64 = 7 * 86_400;
/// What `v` is in the files this reads.
const VERSION: u64 = 1;
/// How Duet's own address for a task starts. macOS hands it to Duet.
const DUET_PREFIX: &str = "aibo://task/";

/// A task's card, as read from the files and checked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub id: String,
    pub task_id: String,
    pub thread_id: String,
    pub session_id: String,
    pub title: String,
    /// One of the buckets Duet sorts tasks into, or empty.
    pub bucket: &'static str,
    /// `claude` or `person`, or empty.
    pub whose: &'static str,
    /// `now` or `waiting`, or empty.
    pub section: &'static str,
    pub done: bool,
    pub proposed_done: bool,
    /// What the task is waiting for the person to answer.
    pub needs_you: Option<String>,
    pub step: Option<String>,
    pub links: Links,
    pub project: String,
    /// A day, `YYYY-MM-DD`.
    pub due: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

/// A card's links. Each is checked before it is kept here.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Links {
    pub duet: Option<String>,
    pub linear: Option<String>,
    pub pr: Option<String>,
    pub pages: Vec<String>,
}

/// The board's columns, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Queued,
    Working,
    NeedsYou,
    Review,
    Done,
}

impl Column {
    /// What the page calls it.
    fn key(self) -> &'static str {
        match self {
            Column::Queued => "queued",
            Column::Working => "working",
            Column::NeedsYou => "needs-you",
            Column::Review => "review",
            Column::Done => "done",
        }
    }
}

/// Where a card goes, and the tags that go with that.
#[derive(Debug, PartialEq, Eq)]
pub struct Place {
    pub column: Column,
    /// Queued, and waiting on someone other than the person.
    pub waiting: bool,
    /// Needs the person because its run failed.
    pub failed: bool,
}

/// Where a card goes at `now`, in seconds since 1970, or `None` for a task
/// finished more than a week ago. The rules are in order and the last one
/// that matches wins: a task the person has to answer goes to Needs you even
/// while it runs, and one up for review or done is no longer asking. What no
/// rule claims is queued: not started, or not heard of yet.
pub fn place(card: &Card, now: i64) -> Option<Place> {
    let failed = card.bucket == "failed";
    let mut column = Column::Queued;
    if card.bucket == "working" {
        column = Column::Working;
    }
    if card.bucket == "blocked" || failed || card.whose == "person" || card.needs_you.is_some() {
        column = Column::NeedsYou;
    }
    if card.bucket == "review_ready" || card.proposed_done {
        column = Column::Review;
    }
    if card.bucket == "completed" || card.done {
        // Without a time it could be from any year, so it goes.
        let at = card.updated_at.as_deref().or(card.created_at.as_deref());
        if now - at.and_then(parse_time)? > DONE_FOR {
            return None;
        }
        column = Column::Done;
    }
    Some(Place {
        column,
        waiting: column == Column::Queued && card.section == "waiting",
        failed: column == Column::NeedsYou && failed,
    })
}

/// Whether `url` is a plain https address: a host of letters, digits, dots
/// and dashes, maybe a port, then printable ASCII with nothing that could end
/// an attribute or start a tag. No name before the host either, which would
/// let `https://linear.app@evil.example/` pass for Linear.
pub fn is_web_link(url: &str) -> bool {
    let printable = url
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && !b"\"'<>\\^`{|}".contains(&byte));
    if url.len() > MAX_URL || !printable {
        return false;
    }
    let Some(rest) = url
        .get(..8)
        .filter(|scheme| scheme.eq_ignore_ascii_case("https://"))
        .map(|_| &url[8..])
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let port_ok = port.is_none_or(|port| {
        port.len() <= 5
            && port.bytes().all(|byte| byte.is_ascii_digit())
            && port
                .parse::<u32>()
                .is_ok_and(|port| (1..=65_535).contains(&port))
    });
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    port_ok && host_ok
}

/// Whether `url` is Duet's own address for a task: exactly `aibo://task/`
/// and an id of letters and digits, which is all macOS gets handed.
pub fn is_duet_link(url: &str) -> bool {
    url.strip_prefix(DUET_PREFIX).is_some_and(|id| {
        !id.is_empty() && id.len() <= MAX_DUET_ID && id.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// Whether a character would change how the text around it reads: control
/// characters, and the marks that turn text right to left, which can make
/// one name look like another.
fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

/// A string from a file, fit to show on one line: anything that could
/// change how the text around it reads becomes a space, and past `max`
/// characters it is cut, with an ellipsis.
fn clean(text: &str, max: usize) -> String {
    let line: String = text
        .chars()
        .map(|c| if is_unsafe_char(c) { ' ' } else { c })
        .collect();
    let line = line.trim();
    if line.chars().count() <= max {
        return line.to_string();
    }
    let cut: String = line.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", cut.trim_end())
}

/// A string field, cleaned, or empty.
fn text(card: &Map<String, Value>, key: &str, max: usize) -> String {
    let given = card.get(key).and_then(Value::as_str);
    given.map(|text| clean(text, max)).unwrap_or_default()
}

/// A string field that may be left out. Empty is the same as left out.
fn optional(card: &Map<String, Value>, key: &str, max: usize) -> Option<String> {
    Some(text(card, key, max)).filter(|text| !text.is_empty())
}

/// A field that is one of a few words, or empty for anything else.
fn one_of(card: &Map<String, Value>, key: &str, words: &[&'static str]) -> &'static str {
    let given = card.get(key).and_then(Value::as_str).unwrap_or_default();
    let known = words.iter().find(|word| **word == given);
    known.copied().unwrap_or_default()
}

/// A time field, kept only if it is one.
fn time(card: &Map<String, Value>, key: &str) -> Option<String> {
    let given = card.get(key).and_then(Value::as_str);
    given
        .filter(|at| parse_time(at).is_some())
        .map(str::to_string)
}

/// Only a real `true` counts, not `"true"` or 1.
fn flag(card: &Map<String, Value>, key: &str) -> bool {
    card.get(key) == Some(&Value::Bool(true))
}

/// Whether a file is of the version this reads. One that does not say is
/// taken to be.
fn is_this_version(file: &Map<String, Value>) -> bool {
    file.get("v").is_none_or(|v| v.as_u64() == Some(VERSION))
}

/// A card's links, keeping only those that are links.
fn parse_links(links: &Value) -> Links {
    let web = |key: &str| {
        let given = links.get(key).and_then(Value::as_str);
        given.filter(|url| is_web_link(url)).map(str::to_string)
    };
    let duet = links.get("duet").and_then(Value::as_str);
    let mut pages: Vec<String> = Vec::new();
    let given = links.get("pages").and_then(Value::as_array);
    for page in given.into_iter().flatten().filter_map(Value::as_str) {
        if is_web_link(page) && pages.len() < MAX_PAGES && !pages.iter().any(|known| known == page)
        {
            pages.push(page.to_string());
        }
    }
    Links {
        duet: duet.filter(|url| is_duet_link(url)).map(str::to_string),
        linear: web("linear"),
        pr: web("pr"),
        pages,
    }
}

/// A card from a file, or `None` if it has no id or title or is of a
/// version this does not read.
fn parse_card(value: &Value) -> Option<Card> {
    let card = value.as_object()?;
    if !is_this_version(card) {
        return None;
    }
    let due = card.get("due").and_then(Value::as_str);
    Some(Card {
        id: optional(card, "id", MAX_NAME)?,
        title: optional(card, "title", MAX_TITLE)?,
        task_id: text(card, "task_id", MAX_NAME),
        thread_id: text(card, "thread_id", MAX_NAME),
        session_id: text(card, "session_id", MAX_NAME),
        bucket: one_of(
            card,
            "bucket",
            &["working", "blocked", "review_ready", "completed", "failed"],
        ),
        whose: one_of(card, "whose", &["claude", "person"]),
        section: one_of(card, "section", &["now", "waiting"]),
        done: flag(card, "done"),
        proposed_done: flag(card, "proposed_done"),
        needs_you: optional(card, "needs_you", MAX_LINE),
        step: optional(card, "step", MAX_LINE),
        links: card.get("links").map(parse_links).unwrap_or_default(),
        project: text(card, "project", MAX_NAME),
        due: due
            .filter(|day| parse_date(day).is_some())
            .map(str::to_string),
        created_at: time(card, "created_at"),
        updated_at: time(card, "updated_at"),
    })
}

/// When `board.json` was written, and its cards. A card in it that is not
/// one is left out, and the rest still count.
fn parse_board(bytes: &[u8]) -> Result<(Option<String>, Vec<Card>), String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| "board.json is not JSON".to_string())?;
    let board = value.as_object().ok_or("board.json is not a board")?;
    if !is_this_version(board) {
        return Err("board.json is of a version this browser does not read".into());
    }
    let cards = board.get("cards").and_then(Value::as_array);
    let cards = cards.ok_or("board.json has no list of cards")?;
    let cards = cards
        .iter()
        .filter_map(parse_card)
        .take(MAX_CARDS)
        .collect();
    Ok((time(board, "synced_at"), cards))
}

fn time_of(at: &Option<String>) -> Option<i64> {
    at.as_deref().and_then(parse_time)
}

/// Fills in what the sync's card left empty from a task's own card of it.
/// Its step and question too, unless the task's card is older than the
/// sync's, when they would be out of date.
fn enrich(known: &mut Card, own: Card) {
    let older = match (time_of(&known.updated_at), time_of(&own.updated_at)) {
        (Some(synced), Some(written)) => written < synced,
        _ => false,
    };
    if !older {
        known.step = known.step.take().or(own.step);
        known.needs_you = known.needs_you.take().or(own.needs_you);
    }
    for (field, given) in [
        (&mut known.task_id, own.task_id),
        (&mut known.thread_id, own.thread_id),
        (&mut known.session_id, own.session_id),
        (&mut known.project, own.project),
    ] {
        if field.is_empty() {
            *field = given;
        }
    }
    known.due = known.due.take().or(own.due);
    known.created_at = known.created_at.take().or(own.created_at);
    known.updated_at = known.updated_at.take().or(own.updated_at);
    let links = &mut known.links;
    links.duet = links.duet.take().or(own.links.duet);
    links.linear = links.linear.take().or(own.links.linear);
    links.pr = links.pr.take().or(own.links.pr);
    for page in own.links.pages {
        if links.pages.len() < MAX_PAGES && !links.pages.contains(&page) {
            links.pages.push(page);
        }
    }
}

/// The sync's cards with what each task wrote of its own. The sync says
/// where a task stands, so a task's own card only fills in what the sync's
/// left empty, see [`enrich`]. A task the sync has not heard of yet comes
/// after the rest, as its card says.
fn merge(synced: Vec<Card>, own: Vec<Card>) -> Vec<Card> {
    let mut cards: Vec<Card> = Vec::new();
    for card in synced {
        if !cards.iter().any(|known| known.id == card.id) {
            cards.push(card);
        }
    }
    for card in own {
        match cards.iter_mut().find(|known| known.id == card.id) {
            Some(known) => enrich(known, card),
            None => cards.push(card),
        }
    }
    cards.truncate(MAX_CARDS);
    cards
}

/// Why a file of the board's was not read.
#[derive(Debug, PartialEq, Eq)]
enum Unread {
    Missing,
    /// A link, a folder, a pipe or a device. None is opened: a pipe would
    /// hang the read.
    NotAFile,
    TooBig,
    Failed,
}

/// A file's bytes, if it is a plain file of at most [`MAX_FILE`].
fn read_small(path: &Path) -> Result<Vec<u8>, Unread> {
    let found = fs::symlink_metadata(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Unread::Missing,
        _ => Unread::Failed,
    })?;
    if !found.is_file() {
        return Err(Unread::NotAFile);
    }
    if found.len() > MAX_FILE {
        return Err(Unread::TooBig);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    // Not through a link, and not waiting if a pipe has taken its place since.
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| Unread::Failed)?;
    if !file.metadata().is_ok_and(|opened| opened.is_file()) {
        return Err(Unread::NotAFile);
    }
    // It may have grown since it was measured.
    let mut bytes = Vec::new();
    let read = file.take(MAX_FILE + 1).read_to_end(&mut bytes);
    read.map_err(|_| Unread::Failed)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(Unread::TooBig);
    }
    Ok(bytes)
}

/// The cards tasks wrote of their own, in the order of their files' names.
/// A name starting with a dot is a file still being written.
fn read_cards(dir: &Path) -> Vec<Card> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .take(MAX_LISTED)
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().and_then(|name| name.to_str());
            name.is_some_and(|name| name.ends_with(".json") && !name.starts_with('.'))
        })
        .collect();
    paths.sort();
    paths.truncate(MAX_CARDS);
    paths
        .iter()
        .filter_map(|path| read_small(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter_map(|card| parse_card(&card))
        .collect()
}

/// What the board's files say, read just now.
#[derive(Debug, Default)]
pub struct Board {
    /// When the sync last wrote `board.json`.
    pub synced_at: Option<String>,
    pub cards: Vec<Card>,
    /// Why `board.json` could not be used, if it could not.
    pub error: Option<String>,
    /// There is no `board.json` at all, as before the first sync.
    pub missing: bool,
}

/// Where the board's files are: `~/.hale/board`, under whatever `HOME` says,
/// so a copy of the browser run with a home of its own has a board of its own.
fn board_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
    Some(PathBuf::from(home).join(".hale").join("board"))
}

/// The board as its files are now. This reads files: not on the main thread.
pub fn read() -> Board {
    match board_dir() {
        Some(dir) => read_in(&dir),
        None => Board {
            error: Some("HOME is not set, so there is no board to read".into()),
            missing: true,
            ..Board::default()
        },
    }
}

fn read_in(dir: &Path) -> Board {
    let mut board = Board::default();
    let mut synced = Vec::new();
    match read_small(&dir.join("board.json")) {
        Ok(bytes) => match parse_board(&bytes) {
            Ok((synced_at, cards)) => {
                board.synced_at = synced_at;
                synced = cards;
            }
            Err(error) => board.error = Some(error),
        },
        Err(Unread::Missing) => {
            board.missing = true;
            board.error = Some("There is no board.json yet".into());
        }
        Err(Unread::TooBig) => board.error = Some("board.json is too big to be a board".into()),
        Err(Unread::NotAFile) => board.error = Some("board.json is not a plain file".into()),
        Err(Unread::Failed) => board.error = Some("board.json could not be read".into()),
    }
    board.cards = merge(synced, read_cards(&dir.join("cards")));
    board
}

/// The kinds of link a card has, as the page names its buttons: `linear`,
/// `pr`, `duet`, and `page0` on for its pages.
fn link_kinds(card: &Card) -> Vec<String> {
    let links = &card.links;
    let named = [
        ("linear", &links.linear),
        ("pr", &links.pr),
        ("duet", &links.duet),
    ];
    let named = named.into_iter().filter(|(_, url)| url.is_some());
    let pages = (0..links.pages.len()).map(|index| format!("page{index}"));
    named
        .map(|(kind, _)| kind.to_string())
        .chain(pages)
        .collect()
}

/// The address behind one of a card's buttons, by the kind the page named.
/// `main` is the card itself: its pull request once it is up for review,
/// else its Linear issue, else its first page.
pub fn link<'a>(card: &'a Card, which: &str, column: Column) -> Option<&'a str> {
    let links = &card.links;
    let page = |index: usize| links.pages.get(index).map(String::as_str);
    match which {
        "main" if column == Column::Review && links.pr.is_some() => links.pr.as_deref(),
        "main" => links.linear.as_deref().or_else(|| page(0)),
        "linear" => links.linear.as_deref(),
        "pr" => links.pr.as_deref(),
        "duet" => links.duet.as_deref(),
        _ => page(which.strip_prefix("page")?.parse().ok()?),
    }
}

impl Board {
    /// The address behind a button of the card with this id, as [`link`],
    /// with the card where it is at `now`. A card no longer on the board has
    /// none.
    pub fn link_of(&self, id: &str, which: &str, now: i64) -> Option<String> {
        let card = self.cards.iter().find(|card| card.id == id)?;
        let place = place(card, now)?;
        link(card, which, place.column).map(str::to_string)
    }

    /// What `orbit://board` is told: each card's column, words and tags, and
    /// which kinds of link it has, never the addresses.
    pub fn to_page(&self, now: i64) -> Value {
        let cards: Vec<Value> = self
            .cards
            .iter()
            .filter_map(|card| {
                let place = place(card, now)?;
                // The question while there is one, unless the task is done.
                let question = card.needs_you.as_ref();
                let question = question.filter(|_| place.column != Column::Done);
                Some(json!({
                    "id": card.id,
                    "title": card.title,
                    "column": place.column.key(),
                    "line": question.or(card.step.as_ref()),
                    "asks": question.is_some(),
                    "waiting": place.waiting,
                    "failed": place.failed,
                    "project": Some(&card.project).filter(|project| !project.is_empty()),
                    "due": card.due,
                    "links": link_kinds(card),
                    "main": link(card, "main", place.column).is_some(),
                }))
            })
            .collect();
        let synced_ago = time_of(&self.synced_at).map(|at| (now - at).max(0));
        json!({
            "cards": cards,
            "syncedAt": self.synced_at,
            "syncedAgo": synced_ago,
            "error": self.error,
            "missing": self.missing,
        })
    }
}

/// Seconds since 1970, now.
pub fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs() as i64)
}

/// Digits, as a number. Nothing else, not even a sign.
fn number(digits: &str) -> Option<i64> {
    let all_digits = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    all_digits.then(|| digits.parse().ok()).flatten()
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970 of a date. Howard Hinnant's days_from_civil, the other
/// way round from `crash::civil_date`: it counts in 400-year eras from a
/// March 1st, so that leap days fall at the end of a year.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Days since 1970 of a `YYYY-MM-DD` date that is one.
fn parse_date(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if !text.is_ascii() || bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let (year, month, day) = (
        number(&text[..4])?,
        number(&text[5..7])?,
        number(&text[8..])?,
    );
    let real = (1..=12).contains(&month) && (1..=days_in_month(year, month)).contains(&day);
    real.then(|| days_from_civil(year, month, day))
}

/// Seconds since 1970 of an RFC 3339 time, such as `2026-11-29T10:04:05Z`,
/// with any fraction of a second and any offset. Anything else is `None`.
fn parse_time(text: &str) -> Option<i64> {
    if !text.is_ascii() || text.len() < 20 || text.len() > 40 {
        return None;
    }
    let days = parse_date(&text[..10])?;
    let bytes = text.as_bytes();
    if !matches!(bytes[10], b'T' | b't') || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let hour = number(&text[11..13])?;
    let minute = number(&text[14..16])?;
    // 60 for a leap second.
    let second = number(&text[17..19])?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &fraction[digits..];
    }
    let offset = match rest.as_bytes() {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let (hours, minutes) = (number(&rest[1..3])?, number(&rest[4..6])?);
            if hours > 23 || minutes > 59 {
                return None;
            }
            let offset = hours * 3600 + minutes * 60;
            if *sign == b'-' {
                -offset
            } else {
                offset
            }
        }
        _ => return None,
    };
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECENT: &str = "2026-11-28T09:30:00Z";
    const OLD: &str = "2026-11-01T09:30:00Z";

    /// The time the tests are run at, as far as the board can tell.
    fn at() -> i64 {
        parse_time("2026-11-29T12:00:00Z").unwrap()
    }

    /// A card with an id and a title, and `fields` over them.
    fn card(fields: Value) -> Card {
        let mut value = json!({ "id": "a", "title": "A task" });
        for (key, field) in fields.as_object().unwrap() {
            value[key] = field.clone();
        }
        parse_card(&value).unwrap()
    }

    fn column(fields: Value) -> Option<Column> {
        place(&card(fields), at()).map(|place| place.column)
    }

    /// A folder of a test's own, with a `cards` folder in it, gone after.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("orbit-board-{name}-{}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(dir.join("cards")).unwrap();
            Scratch(dir)
        }

        fn write(&self, name: &str, text: &str) {
            fs::write(self.0.join(name), text).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn a_card_goes_where_the_last_rule_that_matches_puts_it() {
        assert_eq!(column(json!({})), Some(Column::Queued));
        assert_eq!(column(json!({ "thread_id": "t" })), Some(Column::Queued));
        assert_eq!(
            column(json!({ "thread_id": "t", "bucket": "working" })),
            Some(Column::Working)
        );
        assert_eq!(
            column(json!({ "bucket": "blocked" })),
            Some(Column::NeedsYou)
        );
        assert_eq!(
            column(json!({ "bucket": "failed" })),
            Some(Column::NeedsYou)
        );
        assert_eq!(column(json!({ "whose": "person" })), Some(Column::NeedsYou));
        assert_eq!(
            column(json!({ "bucket": "working", "needs_you": "Which repo?" })),
            Some(Column::NeedsYou)
        );
        assert_eq!(
            column(json!({ "bucket": "review_ready", "needs_you": "Look it over?" })),
            Some(Column::Review)
        );
        assert_eq!(
            column(json!({ "bucket": "working", "proposed_done": true })),
            Some(Column::Review)
        );
        assert_eq!(
            column(json!({ "bucket": "completed", "updated_at": RECENT })),
            Some(Column::Done)
        );
        assert_eq!(
            column(json!({ "bucket": "review_ready", "done": true, "updated_at": RECENT })),
            Some(Column::Done)
        );
    }

    #[test]
    fn a_task_done_more_than_a_week_ago_or_at_no_known_time_leaves_the_board() {
        assert_eq!(
            column(json!({ "bucket": "completed", "updated_at": OLD })),
            None
        );
        assert_eq!(column(json!({ "done": true })), None);
        assert_eq!(
            column(json!({ "done": true, "created_at": RECENT })),
            Some(Column::Done)
        );
        // Only done tasks age out.
        assert_eq!(
            column(json!({ "bucket": "working", "updated_at": OLD })),
            Some(Column::Working)
        );
    }

    #[test]
    fn only_a_queued_card_is_tagged_waiting_and_only_one_needing_you_failed() {
        let queued = place(&card(json!({ "section": "waiting" })), at()).unwrap();
        assert!(queued.waiting && !queued.failed);
        let working = card(json!({ "section": "waiting", "bucket": "working" }));
        assert!(!place(&working, at()).unwrap().waiting);
        let failed = place(&card(json!({ "bucket": "failed" })), at()).unwrap();
        assert_eq!(failed.column, Column::NeedsYou);
        assert!(failed.failed);
        let reviewed = card(json!({ "bucket": "failed", "proposed_done": true }));
        assert!(!place(&reviewed, at()).unwrap().failed);
    }

    #[test]
    fn words_that_are_not_the_known_ones_count_for_nothing() {
        assert_eq!(column(json!({ "bucket": "WORKING" })), Some(Column::Queued));
        assert_eq!(column(json!({ "whose": "Person" })), Some(Column::Queued));
        assert_eq!(
            column(json!({ "proposed_done": "true" })),
            Some(Column::Queued)
        );
        assert_eq!(
            column(json!({ "done": 1, "updated_at": RECENT })),
            Some(Column::Queued)
        );
        assert_eq!(card(json!({ "section": 3 })).section, "");
    }

    #[test]
    fn only_plain_https_addresses_are_links() {
        for good in [
            "https://linear.app/veto/issue/VET-12/board",
            "https://github.com/a/b/pull/3?tab=files#diff-1",
            "https://example.com",
            "https://localhost:8443/x",
            "HTTPS://example.com/",
            "https://a.com/%3Cscript%3E",
        ] {
            assert!(is_web_link(good), "{good}");
        }
        let long = format!("https://a.com/{}", "a".repeat(MAX_URL));
        for bad in [
            "http://example.com/",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,x",
            "aibo://task/abc",
            "https://",
            "https:///x",
            "https://linear.app@evil.example/",
            "https://a b.com/",
            " https://a.com/",
            "https://a.com/\"onmouseover",
            "https://a.com/<script>",
            "https://a.com/'x",
            "https://a.com\\@evil.example/",
            "https://ex_ample.com/",
            "https://-a.com/",
            "https://a..com/",
            "https://a.com.:443/",
            "https://a.com:0/",
            "https://a.com:99999/",
            "https://a.com:/",
            "https://a.com:1:2/",
            "https://ëxample.com/",
            "https://a.com/\u{202e}",
            "https://a.com/\n",
            &long,
        ] {
            assert!(!is_web_link(bad), "{bad}");
        }
    }

    #[test]
    fn only_duets_own_task_addresses_go_to_duet() {
        assert!(is_duet_link("aibo://task/abc123"));
        let long = format!("aibo://task/{}", "a".repeat(MAX_DUET_ID + 1));
        for bad in [
            "aibo://task/",
            "aibo://task/abc-123",
            "aibo://task/abc/../x",
            "aibo://task/abc?open=1",
            "aibo://task/abc ",
            "aibo://task/ábc",
            "aibo://chat/abc",
            "AIBO://task/abc",
            "https://claude.ai/",
            &long,
        ] {
            assert!(!is_duet_link(bad), "{bad}");
        }
    }

    #[test]
    fn links_that_are_not_links_are_dropped() {
        let pages: Vec<String> = (0..10).map(|n| format!("https://a.com/{n}")).collect();
        let mut given = vec![json!("https://a.com/0"), json!("ftp://b.com/"), json!(7)];
        given.extend(pages.iter().map(|page| json!(page)));
        let kept = card(json!({ "links": {
            "duet": "aibo://task/T1",
            "linear": "javascript:alert(1)",
            "pr": "https://github.com/a/b/pull/1",
            "pages": given,
            "other": "https://a.com/",
        }}))
        .links;
        assert_eq!(kept.duet.as_deref(), Some("aibo://task/T1"));
        assert_eq!(kept.linear, None);
        assert_eq!(kept.pr.as_deref(), Some("https://github.com/a/b/pull/1"));
        assert_eq!(kept.pages, pages[..MAX_PAGES]);
        assert_eq!(
            card(json!({ "links": "https://a.com/" })).links,
            Links::default()
        );
    }

    #[test]
    fn strings_are_cut_to_size_and_kept_to_one_line() {
        let long = card(json!({
            "title": "t".repeat(1000),
            "step": "s".repeat(1000),
            "needs_you": "Which one?\nThe other\u{202e}",
            "project": "p".repeat(1000),
        }));
        assert_eq!(long.title.chars().count(), MAX_TITLE);
        assert!(long.title.ends_with('…'));
        assert_eq!(long.step.unwrap().chars().count(), MAX_LINE);
        assert_eq!(long.needs_you.as_deref(), Some("Which one? The other"));
        assert_eq!(long.project.chars().count(), MAX_NAME);
        assert_eq!(clean("éééé", 3), "éé…");
        assert_eq!(clean("  \t ", 3), "");
    }

    #[test]
    fn a_card_needs_an_id_a_title_and_this_version() {
        assert!(parse_card(&json!({ "id": "a", "title": "A", "v": 1 })).is_some());
        for not_one in [
            json!({ "title": "A" }),
            json!({ "id": "a" }),
            json!({ "id": " \n", "title": "A" }),
            json!({ "id": 3, "title": "A" }),
            json!({ "id": "a", "title": "A", "v": 2 }),
            json!({ "id": "a", "title": "A", "v": "1" }),
            json!(["a", "A"]),
            json!("a"),
        ] {
            assert_eq!(parse_card(&not_one), None, "{not_one}");
        }
    }

    #[test]
    fn a_due_day_is_kept_only_if_it_is_one() {
        assert_eq!(
            card(json!({ "due": "2026-12-03" })).due.as_deref(),
            Some("2026-12-03")
        );
        assert_eq!(
            card(json!({ "due": "2024-02-29" })).due.as_deref(),
            Some("2024-02-29")
        );
        for not_one in [
            "2026-02-29",
            "2026-13-01",
            "2026-12-3",
            "12/03/2026",
            "soon",
        ] {
            assert_eq!(card(json!({ "due": not_one })).due, None, "{not_one}");
        }
    }

    #[test]
    fn times_are_rfc_3339_and_nothing_else() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(
            parse_time("2024-02-29T12:30:15.250+02:00"),
            Some(1_709_164_800 + 45_015 - 7_200)
        );
        assert_eq!(
            parse_time("2026-11-29t10:00:00-08:00"),
            parse_time("2026-11-29T18:00:00Z")
        );
        for not_one in [
            "2026-11-29",
            "2026-11-29T10:00:00",
            "2026-11-29 10:00:00Z",
            "2026-11-29T24:00:00Z",
            "2026-11-29T10:00:00.Z",
            "2026-11-29T10:00:00+0800",
            "2026-11-29T10:00:00Z ",
            "2026-11-29T1é:00:00Z",
            "yesterday",
        ] {
            assert_eq!(parse_time(not_one), None, "{not_one}");
        }
    }

    #[test]
    fn days_are_counted_the_same_both_ways() {
        for (year, month, day) in [(1970, 1, 1), (2000, 2, 29), (2024, 12, 31), (2026, 11, 29)] {
            let days = days_from_civil(year, month, day);
            assert_eq!(
                crate::crash::civil_date(days),
                (year, month as u32, day as u32)
            );
        }
    }

    #[test]
    fn the_sync_says_where_a_task_stands_and_its_own_card_fills_in_the_rest() {
        let synced = vec![card(json!({
            "bucket": "working",
            "updated_at": "2026-11-29T10:00:00Z",
            "links": { "linear": "https://linear.app/i/1" },
        }))];
        let own = vec![
            card(json!({
                "title": "Another title",
                "bucket": "completed",
                "done": true,
                "step": "Writing tests",
                "needs_you": "Which branch?",
                "project": "Hale",
                "updated_at": "2026-11-29T11:00:00Z",
                "links": {
                    "linear": "https://evil.example/",
                    "pr": "https://github.com/a/b/pull/2",
                    "pages": ["https://a.com/"],
                },
            })),
            card(json!({ "id": "b", "title": "New", "bucket": "working" })),
        ];
        let merged = merge(synced, own);
        let ids: Vec<&str> = merged.iter().map(|card| card.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        let a = &merged[0];
        assert_eq!(a.title, "A task");
        assert_eq!((a.bucket, a.done), ("working", false));
        assert_eq!(a.step.as_deref(), Some("Writing tests"));
        assert_eq!(a.needs_you.as_deref(), Some("Which branch?"));
        assert_eq!(a.project, "Hale");
        assert_eq!(a.links.linear.as_deref(), Some("https://linear.app/i/1"));
        assert_eq!(a.links.pr.as_deref(), Some("https://github.com/a/b/pull/2"));
        assert_eq!(a.links.pages, ["https://a.com/"]);
        assert_eq!(merged[1].bucket, "working");
    }

    #[test]
    fn a_tasks_card_older_than_the_syncs_brings_back_no_old_question() {
        let synced = vec![card(json!({ "updated_at": "2026-11-29T11:00:00Z" }))];
        let own = vec![card(json!({
            "needs_you": "Which branch?",
            "step": "Asking",
            "updated_at": "2026-11-29T10:00:00Z",
            "links": { "pr": "https://github.com/a/b/pull/2" },
        }))];
        let merged = merge(synced, own);
        assert_eq!(
            (merged[0].needs_you.as_ref(), merged[0].step.as_ref()),
            (None, None)
        );
        assert!(merged[0].links.pr.is_some());
    }

    #[test]
    fn the_first_of_two_synced_cards_with_one_id_counts() {
        let synced = vec![
            card(json!({ "bucket": "working" })),
            card(json!({ "bucket": "completed" })),
        ];
        let merged = merge(synced, Vec::new());
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].bucket, "working");
    }

    #[test]
    fn the_board_holds_so_many_cards_and_the_syncs_come_first() {
        let synced = (0..MAX_CARDS + 50).map(|n| card(json!({ "id": format!("s{n}") })));
        let merged = merge(synced.collect(), vec![card(json!({ "id": "late" }))]);
        assert_eq!(merged.len(), MAX_CARDS);
        assert!(merged.iter().all(|card| card.id != "late"));

        let many: Vec<Value> = (0..MAX_CARDS + 50)
            .map(|n| json!({ "id": format!("s{n}"), "title": "S" }))
            .collect();
        let file = json!({ "v": 1, "cards": many }).to_string();
        let (_, cards) = parse_board(file.as_bytes()).unwrap();
        assert_eq!(cards.len(), MAX_CARDS);
    }

    #[test]
    fn the_card_itself_opens_its_pr_in_review_else_its_issue_else_its_page() {
        let links = json!({
            "linear": "https://linear.app/i/1",
            "pr": "https://github.com/a/b/pull/1",
            "pages": ["https://a.com/"],
            "duet": "aibo://task/T1",
        });
        let full = card(json!({ "links": links }));
        let pr = Some("https://github.com/a/b/pull/1");
        assert_eq!(link(&full, "main", Column::Review), pr);
        assert_eq!(
            link(&full, "main", Column::Working),
            Some("https://linear.app/i/1")
        );
        let pages = card(json!({ "links": { "pages": ["https://a.com/"] } }));
        assert_eq!(link(&pages, "main", Column::Review), Some("https://a.com/"));
        assert_eq!(link(&card(json!({})), "main", Column::Queued), None);
        assert_eq!(link(&full, "pr", Column::Queued), pr);
        assert_eq!(link(&full, "duet", Column::Queued), Some("aibo://task/T1"));
        assert_eq!(link(&full, "page0", Column::Queued), Some("https://a.com/"));
        for none in ["page1", "page", "page-1", "https://evil.example/", ""] {
            assert_eq!(link(&full, none, Column::Queued), None, "{none}");
        }
    }

    #[test]
    fn a_card_off_the_board_opens_nothing() {
        let board = Board {
            cards: vec![card(json!({
                "done": true,
                "updated_at": OLD,
                "links": { "linear": "https://linear.app/i/1" },
            }))],
            ..Board::default()
        };
        assert_eq!(board.link_of("a", "linear", at()), None);
        assert_eq!(board.link_of("b", "linear", at()), None);
    }

    #[test]
    fn the_page_is_told_the_kinds_of_link_never_the_addresses() {
        let board = Board {
            synced_at: Some("2026-11-29T11:55:00Z".into()),
            cards: vec![card(json!({
                "bucket": "blocked",
                "needs_you": "Which repo?",
                "step": "Looking",
                "secret": "unknown field",
                "links": {
                    "linear": "https://linear.app/i/1",
                    "duet": "aibo://task/T1",
                    "pages": ["https://a.com/", "https://b.com/"],
                },
            }))],
            ..Board::default()
        };
        let page = board.to_page(at());
        let text = page.to_string();
        for leak in ["https://", "aibo://", "secret", "Looking"] {
            assert!(!text.contains(leak), "{leak} in {text}");
        }
        let sent = &page["cards"][0];
        assert_eq!(sent["links"], json!(["linear", "duet", "page0", "page1"]));
        assert_eq!(sent["column"], "needs-you");
        assert_eq!(
            (&sent["line"], &sent["asks"]),
            (&json!("Which repo?"), &json!(true))
        );
        assert_eq!(sent["main"], true);
        assert_eq!(page["syncedAgo"], 300);
    }

    #[test]
    fn with_no_board_yet_the_tasks_own_cards_still_show() {
        let scratch = Scratch::new("missing");
        scratch.write(
            "cards/b.json",
            r#"{"v":1,"id":"b","title":"B","bucket":"working"}"#,
        );
        scratch.write(
            "cards/.a.json",
            r#"{"id":"a","title":"Still being written"}"#,
        );
        scratch.write("cards/c.txt", r#"{"id":"c","title":"Not a card's name"}"#);
        scratch.write("cards/d.json", "not json");
        let board = read_in(&scratch.0);
        assert!(board.missing);
        assert!(board.error.is_some());
        assert_eq!(board.synced_at, None);
        let ids: Vec<&str> = board.cards.iter().map(|card| card.id.as_str()).collect();
        assert_eq!(ids, ["b"]);
        assert_eq!(board.to_page(at())["syncedAgo"], Value::Null);
    }

    #[test]
    fn a_board_that_is_not_one_says_so_and_a_bad_card_in_it_is_left_out() {
        let scratch = Scratch::new("invalid");
        for not_one in ["{not json", r#"{"v":2,"cards":[]}"#, r#"{"v":1}"#, "[]"] {
            scratch.write("board.json", not_one);
            let board = read_in(&scratch.0);
            assert!(board.error.is_some() && !board.missing, "{not_one}");
            assert!(board.cards.is_empty());
        }
        scratch.write(
            "board.json",
            r#"{"v":1,"synced_at":"yesterday","cards":[{"id":"a","title":"A"},{"title":"No id"}]}"#,
        );
        let board = read_in(&scratch.0);
        assert_eq!((board.error, board.synced_at), (None, None));
        assert_eq!(board.cards.len(), 1);
    }

    #[test]
    fn a_file_too_big_is_not_read() {
        let scratch = Scratch::new("big");
        let step = "x".repeat(MAX_FILE as usize);
        let big = format!(r#"{{"id":"big","title":"Big","step":"{step}"}}"#);
        scratch.write("cards/big.json", &big);
        scratch.write("board.json", &format!(r#"{{"v":1,"cards":[{big}]}}"#));
        let board = read_in(&scratch.0);
        assert!(board.cards.is_empty());
        assert!(!board.missing);
        assert_eq!(
            read_small(&scratch.0.join("board.json")),
            Err(Unread::TooBig)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_or_a_folder_in_place_of_a_file_is_not_read() {
        let scratch = Scratch::new("link");
        scratch.write("elsewhere.json", r#"{"id":"x","title":"X"}"#);
        std::os::unix::fs::symlink(
            scratch.0.join("elsewhere.json"),
            scratch.0.join("cards/x.json"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            scratch.0.join("elsewhere.json"),
            scratch.0.join("board.json"),
        )
        .unwrap();
        fs::create_dir(scratch.0.join("cards/y.json")).unwrap();
        let board = read_in(&scratch.0);
        assert!(board.cards.is_empty());
        assert_eq!(
            board.error.as_deref(),
            Some("board.json is not a plain file")
        );
    }
}
