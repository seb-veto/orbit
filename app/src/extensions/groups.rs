//! Browser-owned tab groups for Alloy pages, which have no Chromium tab strip.
//!
//! Keep one `Groups` in each profile's extension hub. All extensions in that
//! profile see the same groups. Call `reconcile` with the hub's current tabs
//! before serving calls; never include another profile's tabs. The hub remains
//! responsible for permissions and for delivering the returned events.
//!
//! This module tracks membership and metadata. Unsupported physical operations
//! such as collapsing or moving whole groups must not report success.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicI64, Ordering},
};

use serde_json::{json, Map, Value};

pub const GROUP_ID_NONE: i64 = -1;
const WINDOW_ID_CURRENT: i64 = -2;
const COLORS: &[&str] = &[
    "grey", "blue", "red", "yellow", "green", "pink", "purple", "cyan", "orange",
];
static NEXT_GROUP_ID: AtomicI64 = AtomicI64::new(1);

#[derive(Clone, Debug, PartialEq)]
pub struct GroupEvent {
    pub name: &'static str,
    pub args: Value,
}

#[derive(Clone, Debug)]
struct Group {
    id: i64,
    window: i64,
    title: String,
    color: String,
    tabs: BTreeSet<i64>,
}

impl Group {
    fn value(&self) -> Value {
        json!({
            "id": self.id,
            "windowId": self.window,
            "title": self.title,
            "color": self.color,
            "collapsed": false,
            "shared": false,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Groups {
    groups: BTreeMap<i64, Group>,
    events: Vec<GroupEvent>,
}

impl Groups {
    pub fn group_id(&self, tab: i64) -> i64 {
        self.groups
            .values()
            .find(|group| group.tabs.contains(&tab))
            .map(|group| group.id)
            .unwrap_or(GROUP_ID_NONE)
    }

    pub fn get(&self, id: i64) -> Result<Value, String> {
        self.groups
            .get(&id)
            .map(Group::value)
            .ok_or_else(|| no_group(id))
    }

    /// Group live, unpinned tabs in one window. Moving tabs between windows is
    /// deliberately separate: changing metadata alone would lie to callers.
    pub fn group(
        &mut self,
        options: &Value,
        live_tabs: &[Value],
        current_window: Option<i64>,
    ) -> Result<Value, String> {
        let options = object(options, "group options")?;
        let ids = tab_ids(options.get("tabIds").ok_or("No tabIds")?)?;
        let tabs = live_index(live_tabs);
        let chosen = ids
            .iter()
            .map(|id| {
                let tab = tabs.get(id).ok_or_else(|| no_tab(*id))?;
                if tab["pinned"] == true {
                    return Err("Pinned tabs cannot be grouped".to_string());
                }
                Ok(*tab)
            })
            .collect::<Result<Vec<_>, String>>()?;
        let existing = optional_integer(options, "groupId")?;
        if existing.is_some() && options.contains_key("createProperties") {
            return Err("Specify groupId or createProperties, not both".to_string());
        }
        let window = if let Some(id) = existing {
            self.groups.get(&id).ok_or_else(|| no_group(id))?.window
        } else {
            let requested = if let Some(properties) = options.get("createProperties") {
                optional_integer(object(properties, "createProperties")?, "windowId")?
            } else {
                None
            };
            resolve_window(
                requested,
                current_window,
                chosen[0]["windowId"].as_i64().ok_or("Tab has no window")?,
            )?
        };
        for tab in &chosen {
            if tab["windowId"].as_i64() != Some(window) {
                return Err("All grouped tabs must already be in the target window".to_string());
            }
        }
        // All validation, including ID allocation, precedes mutation.
        let id = match existing {
            Some(id) => id,
            None => allocate_id()?,
        };
        self.detach(&ids, existing);
        let created = !self.groups.contains_key(&id);
        let group = self.groups.entry(id).or_insert_with(|| Group {
            id,
            window,
            title: String::new(),
            color: "grey".to_string(),
            tabs: BTreeSet::new(),
        });
        group.tabs.extend(ids);
        let value = group.value();
        if created {
            self.push("tabGroups.onCreated", value);
        }
        Ok(json!(id))
    }

    /// Validate the entire request before changing any membership.
    pub fn ungroup(&mut self, ids: &Value, live_tabs: &[Value]) -> Result<Value, String> {
        let ids = tab_ids(ids)?;
        let tabs = live_index(live_tabs);
        for id in &ids {
            if !tabs.contains_key(id) {
                return Err(no_tab(*id));
            }
        }
        self.detach(&ids, None);
        Ok(Value::Null)
    }

    pub fn query(&self, info: &Value, current_window: Option<i64>) -> Result<Value, String> {
        let info = object(info, "tab group query")?;
        let collapsed = optional_bool(info, "collapsed")?;
        let shared = optional_bool(info, "shared")?;
        let color = optional_string(info, "color")?;
        if let Some(color) = color {
            valid_color(color)?;
        }
        let title = optional_string(info, "title")?;
        if title.is_some_and(|title| title.len() > 2048) {
            return Err("Title query is too long".to_string());
        }
        let window = optional_integer(info, "windowId")?
            .map(|window| resolve_window(Some(window), current_window, 0))
            .transpose()?;
        let groups: Vec<Value> = self
            .groups
            .values()
            .filter(|group| {
                collapsed.is_none_or(|value| !value)
                    && shared.is_none_or(|value| !value)
                    && color.is_none_or(|value| value == group.color)
                    && title.is_none_or(|pattern| wildcard(pattern, &group.title))
                    && window.is_none_or(|value| value == group.window)
            })
            .map(Group::value)
            .collect();
        Ok(Value::Array(groups))
    }

    pub fn update(&mut self, id: i64, properties: &Value) -> Result<Value, String> {
        let properties = object(properties, "tab group properties")?;
        let title = optional_string(properties, "title")?;
        if title.is_some_and(|title| title.len() > 1024) {
            return Err("Tab group title is too long".to_string());
        }
        let color = optional_string(properties, "color")?;
        if let Some(color) = color {
            valid_color(color)?;
        }
        if optional_bool(properties, "collapsed")? == Some(true) {
            return Err("Collapsing tab groups is not supported in Rings".to_string());
        }
        let group = self.groups.get_mut(&id).ok_or_else(|| no_group(id))?;
        let before = group.value();
        if let Some(title) = title {
            group.title = title.to_string();
        }
        if let Some(color) = color {
            group.color = color.to_string();
        }
        let value = group.value();
        if before != value {
            self.push("tabGroups.onUpdated", value.clone());
        }
        Ok(value)
    }

    /// Forget closed tabs, newly pinned tabs, and tabs moved out of their
    /// group's window outside a group move. Empty groups disappear immediately.
    pub fn reconcile(&mut self, live_tabs: &[Value]) {
        let tabs = live_index(live_tabs);
        for group in self.groups.values_mut() {
            group.tabs.retain(|id| {
                tabs.get(id).is_some_and(|tab| {
                    tab["windowId"].as_i64() == Some(group.window) && tab["pinned"] != true
                })
            });
        }
        self.remove_empty();
    }

    pub fn take_events(&mut self) -> Vec<GroupEvent> {
        std::mem::take(&mut self.events)
    }

    fn detach(&mut self, ids: &[i64], keep: Option<i64>) {
        for group in self.groups.values_mut() {
            if Some(group.id) != keep {
                for id in ids {
                    group.tabs.remove(id);
                }
            }
        }
        self.remove_empty();
    }

    fn remove_empty(&mut self) {
        let empty: Vec<i64> = self
            .groups
            .values()
            .filter(|group| group.tabs.is_empty())
            .map(|group| group.id)
            .collect();
        for id in empty {
            if let Some(group) = self.groups.remove(&id) {
                self.push("tabGroups.onRemoved", group.value());
            }
        }
    }

    fn push(&mut self, name: &'static str, group: Value) {
        self.events.push(GroupEvent {
            name,
            args: json!([group]),
        });
    }
}

fn allocate_id() -> Result<i64, String> {
    let mut id = NEXT_GROUP_ID.load(Ordering::Relaxed);
    loop {
        let next = id
            .checked_add(1)
            .filter(|next| *next <= i32::MAX as i64)
            .ok_or("No tab group IDs remain")?;
        match NEXT_GROUP_ID.compare_exchange_weak(id, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(id),
            Err(observed) => id = observed,
        }
    }
}

fn live_index(tabs: &[Value]) -> BTreeMap<i64, &Value> {
    tabs.iter()
        .filter_map(|tab| tab["id"].as_i64().map(|id| (id, tab)))
        .collect()
}

fn object<'a>(value: &'a Value, name: &str) -> Result<&'a Map<String, Value>, String> {
    value.as_object().ok_or_else(|| format!("Invalid {name}"))
}

fn optional_integer(object: &Map<String, Value>, key: &str) -> Result<Option<i64>, String> {
    object
        .get(key)
        .map(|value| {
            value
                .as_i64()
                .ok_or_else(|| format!("{key} must be an integer"))
        })
        .transpose()
}

fn optional_bool(object: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    object
        .get(key)
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| format!("{key} must be a boolean"))
        })
        .transpose()
}

fn optional_string<'a>(
    object: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, String> {
    object
        .get(key)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| format!("{key} must be a string"))
        })
        .transpose()
}

fn resolve_window(
    requested: Option<i64>,
    current: Option<i64>,
    fallback: i64,
) -> Result<i64, String> {
    match requested.unwrap_or(fallback) {
        WINDOW_ID_CURRENT => current.ok_or_else(|| "No current window".to_string()),
        id if id >= 0 => Ok(id),
        _ => Err("Invalid windowId".to_string()),
    }
}

fn tab_ids(value: &Value) -> Result<Vec<i64>, String> {
    let values: Vec<&Value> = match value {
        Value::Array(values) => values.iter().collect(),
        _ => vec![value],
    };
    if values.is_empty() {
        return Err("tabIds must contain at least one tab".to_string());
    }
    let mut ids = BTreeSet::new();
    for value in values {
        let id = value
            .as_i64()
            .filter(|id| *id >= 0)
            .ok_or("tabIds must contain nonnegative integers")?;
        ids.insert(id);
    }
    Ok(ids.into_iter().collect())
}

fn valid_color(color: &str) -> Result<(), String> {
    COLORS
        .contains(&color)
        .then_some(())
        .ok_or_else(|| "Invalid tab group color".to_string())
}

fn no_group(id: i64) -> String {
    format!("No group with id: {id}.")
}

fn no_tab(id: i64) -> String {
    format!("No tab with id: {id}.")
}

/// Small bounded glob matcher; no regex compiled from extension input.
fn wildcard(pattern: &str, title: &str) -> bool {
    let title: Vec<char> = title.chars().collect();
    let mut matched = vec![false; title.len() + 1];
    matched[0] = true;
    for character in pattern.chars() {
        if character == '*' {
            for index in 1..matched.len() {
                matched[index] |= matched[index - 1];
            }
        } else {
            for index in (1..matched.len()).rev() {
                matched[index] =
                    matched[index - 1] && (character == '?' || character == title[index - 1]);
            }
            matched[0] = false;
        }
    }
    matched[title.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: i64, window: i64, index: usize) -> Value {
        json!({"id": id, "windowId": window, "index": index, "pinned": false})
    }

    fn create(groups: &mut Groups, ids: Value, tabs: &[Value]) -> i64 {
        groups
            .group(&json!({"tabIds": ids}), tabs, None)
            .unwrap()
            .as_i64()
            .unwrap()
    }

    #[test]
    fn independent_groups_keep_exact_membership() {
        let tabs = vec![tab(1, 10, 0), tab(2, 10, 1), tab(3, 10, 2)];
        let mut groups = Groups::default();
        let first = create(&mut groups, json!([1]), &tabs);
        let second = create(&mut groups, json!([2, 3]), &tabs);
        assert_ne!(first, second);
        assert_eq!(groups.group_id(1), first);
        assert_eq!(groups.group_id(2), second);
        assert_eq!(groups.group_id(3), second);
        assert_eq!(groups.group_id(4), GROUP_ID_NONE);
        groups
            .group(&json!({"tabIds": [1], "groupId": second}), &tabs, None)
            .unwrap();
        assert!(groups.get(first).is_err());
        assert_eq!(groups.group_id(1), second);
        assert_eq!(
            groups
                .query(&json!({}), None)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn invalid_batch_does_not_partly_ungroup_or_reassign_tabs() {
        let tabs = vec![tab(1, 10, 0), tab(2, 20, 0)];
        let mut groups = Groups::default();
        let id = create(&mut groups, json!(1), &tabs);
        groups.take_events();
        assert!(groups.ungroup(&json!([1, 999]), &tabs).is_err());
        assert!(groups
            .group(&json!({"tabIds": [1, 999]}), &tabs, None)
            .is_err());
        assert!(groups
            .group(&json!({"tabIds": [1, 2]}), &tabs, None)
            .is_err());
        assert_eq!(groups.group_id(1), id);
        assert!(groups.take_events().is_empty());
    }

    #[test]
    fn profile_state_is_separate_and_ids_are_not_reused() {
        let tabs = vec![tab(1, 10, 0)];
        let mut profile_one = Groups::default();
        let mut profile_two = Groups::default();
        let first = create(&mut profile_one, json!(1), &tabs);
        let second = create(&mut profile_two, json!(1), &tabs);
        assert_ne!(first, second);
        assert!(profile_two.get(first).is_err());
        assert_eq!(profile_one.group_id(1), first);
        assert_eq!(profile_two.group_id(1), second);
    }

    #[test]
    fn regrouping_same_members_keeps_group_identity() {
        let tabs = vec![tab(1, 10, 0)];
        let mut groups = Groups::default();
        let id = create(&mut groups, json!(1), &tabs);
        groups.take_events();
        let result = groups
            .group(&json!({"tabIds": [1, 1], "groupId": id}), &tabs, None)
            .unwrap();
        assert_eq!(result, json!(id));
        assert!(groups.take_events().is_empty());
    }

    #[test]
    fn update_and_query_agree_and_invalid_update_is_atomic() {
        let tabs = vec![tab(1, 10, 0), tab(2, 20, 0)];
        let mut groups = Groups::default();
        let first = create(&mut groups, json!(1), &tabs);
        create(&mut groups, json!(2), &tabs);
        let changed = groups
            .update(
                first,
                &json!({"title":"Claude café","color":"orange","collapsed":false}),
            )
            .unwrap();
        assert!(groups
            .update(first, &json!({"title":"wrong","collapsed":"yes"}))
            .is_err());
        assert!(groups
            .update(first, &json!({"title":"wrong","collapsed":true}))
            .is_err());
        assert_eq!(groups.get(first).unwrap(), changed);
        assert_eq!(
            groups.query(&json!({"collapsed":true}), None).unwrap(),
            json!([])
        );
        assert_eq!(
            groups
                .query(
                    &json!({"windowId":-2,"title":"Claude caf?","color":"orange","collapsed":false}),
                    Some(10)
                )
                .unwrap(),
            json!([changed])
        );
        assert_eq!(
            groups.query(&json!({"shared":true}), None).unwrap(),
            json!([])
        );
        assert!(groups.query(&json!({"windowId":-2}), None).is_err());
    }

    #[test]
    fn closing_or_pinning_last_member_removes_group_and_emits_event() {
        let tabs = vec![tab(1, 10, 0), tab(2, 10, 1)];
        let mut groups = Groups::default();
        let id = create(&mut groups, json!([1, 2]), &tabs);
        groups.take_events();
        groups.reconcile(&[tab(2, 10, 0)]);
        assert_eq!(groups.group_id(2), id);
        assert!(groups.take_events().is_empty());
        let mut pinned = tab(2, 10, 0);
        pinned["pinned"] = json!(true);
        groups.reconcile(&[pinned]);
        assert!(groups.get(id).is_err());
        let events = groups.take_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].name, "tabGroups.onRemoved");
        assert_eq!(events[0].args[0]["id"], json!(id));
    }

    #[test]
    fn pinned_tabs_unknown_groups_and_cross_window_joins_are_refused() {
        let mut pinned = tab(2, 10, 1);
        pinned["pinned"] = json!(true);
        let tabs = vec![tab(1, 10, 0), pinned, tab(3, 20, 0)];
        let mut groups = Groups::default();
        let id = create(&mut groups, json!(1), &tabs);
        assert!(groups.group(&json!({"tabIds":[2]}), &tabs, None).is_err());
        assert!(groups
            .group(&json!({"tabIds":[3],"groupId":id}), &tabs, None)
            .is_err());
        assert!(groups
            .group(&json!({"tabIds":[1],"groupId":999999}), &tabs, None)
            .is_err());
        assert!(groups
            .group(
                &json!({"tabIds":[1],"groupId":id,"createProperties":{}}),
                &tabs,
                None
            )
            .is_err());
        assert_eq!(groups.group_id(1), id);
    }
}
