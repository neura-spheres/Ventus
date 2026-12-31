use crate::browser::{tab::Tab, workspace::Workspace};
use std::collections::{HashMap, VecDeque};

const MAX_CLOSED_TABS: usize = 20;
const MAX_NAV_STACK: usize = 100;

pub struct TabManager {
    pub workspaces: Vec<Workspace>,
    pub active_workspace_id: String,
    pub tabs: Vec<Tab>,
    pub active_tab_id: Option<String>,
    /// Addresses of closed tabs, newest first: `[normal, incognito]`.
    pub closed_tabs: [VecDeque<String>; 2],
}

impl TabManager {
    pub fn new() -> Self {
        let default_ws = Workspace::default();
        let ws_id = default_ws.id.clone();
        let initial_tab = Tab::new(ws_id.clone(), Tab::new_tab_url());
        let tab_id = initial_tab.id.clone();

        Self {
            workspaces: vec![default_ws],
            active_workspace_id: ws_id,
            tabs: vec![initial_tab],
            active_tab_id: Some(tab_id),
            closed_tabs: Default::default(),
        }
    }

    pub fn tab_is_incognito(&self, tab_id: &str) -> bool {
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return false;
        };
        self.workspaces
            .iter()
            .find(|w| w.id == tab.workspace_id)
            .map(|w| w.is_incognito)
            .unwrap_or(false)
    }

    pub fn has_incognito(&self) -> bool {
        self.workspaces.iter().any(|w| w.is_incognito)
    }

    pub fn active_workspace(&self) -> Option<&Workspace> {
        self.workspaces
            .iter()
            .find(|w| w.id == self.active_workspace_id)
    }

    /// Swaps the fresh startup workspace for the saved ones and moves startup tabs into the first.
    pub fn adopt_workspaces(&mut self, saved: Vec<Workspace>) {
        let Some(ws_id) = saved.first().map(|ws| ws.id.clone()) else {
            return;
        };
        for tab in &mut self.tabs {
            tab.workspace_id = ws_id.clone();
        }
        self.active_workspace_id = ws_id;
        self.workspaces = saved;
    }

    pub fn add_workspace(
        &mut self,
        name: impl Into<String>,
        is_incognito: bool,
        icon: Option<String>,
    ) -> &mut Workspace {
        let mut ws = Workspace::new(name, is_incognito, icon);
        ws.position = self.workspaces.len() as i32;
        self.workspaces.push(ws);
        let idx = self.workspaces.len() - 1;
        let ws_id = self.workspaces[idx].id.clone();
        let tab = Tab::new(ws_id.clone(), Tab::new_tab_url());
        self.tabs.push(tab);
        &mut self.workspaces[idx]
    }

    pub fn switch_workspace(&mut self, id: &str) -> bool {
        if self.workspaces.iter().any(|w| w.id == id) {
            let now = chrono::Utc::now().timestamp_millis();
            self.touch_active_tab(now);
            self.active_workspace_id = id.to_string();
            let last_active = self
                .workspace_tabs(id)
                .max_by_key(|t| t.last_active_at)
                .map(|t| t.id.clone());
            self.active_tab_id = last_active;
            self.touch_active_tab(now);
            true
        } else {
            false
        }
    }

    pub fn delete_workspace(&mut self, id: &str) -> bool {
        if self.workspaces.len() <= 1 {
            return false;
        }
        let pos = self.workspaces.iter().position(|w| w.id == id);
        if let Some(idx) = pos {
            self.workspaces.remove(idx);
            self.tabs.retain(|t| t.workspace_id != id);
            if self.active_workspace_id == id {
                let new_ws_id = self.workspaces[0].id.clone();
                let new_tab_id = self
                    .tabs
                    .iter()
                    .find(|t| t.workspace_id == new_ws_id)
                    .map(|t| t.id.clone());
                self.active_workspace_id = new_ws_id;
                self.active_tab_id = new_tab_id;
            }
            true
        } else {
            false
        }
    }

    pub fn workspace_tabs<'a>(&'a self, workspace_id: &'a str) -> impl Iterator<Item = &'a Tab> {
        self.tabs
            .iter()
            .filter(move |t| t.workspace_id == workspace_id)
    }

    pub fn active_workspace_tabs(&self) -> Vec<&Tab> {
        let ws_id = self.active_workspace_id.as_str();
        let mut pinned = Vec::new();
        let mut regular = Vec::with_capacity(self.tabs.len());
        for t in &self.tabs {
            if t.workspace_id == ws_id {
                if t.pinned {
                    pinned.push(t);
                } else {
                    regular.push(t);
                }
            }
        }
        if pinned.is_empty() {
            return regular;
        }
        pinned.reserve(regular.len());
        pinned.extend(regular);
        pinned
    }

    pub fn workspace_tab_counts(&self) -> HashMap<String, usize> {
        let mut counts: HashMap<String, usize> = self
            .workspaces
            .iter()
            .map(|ws| (ws.id.clone(), 0))
            .collect();
        for tab in &self.tabs {
            if let Some(c) = counts.get_mut(&tab.workspace_id) {
                *c += 1;
            }
        }
        counts
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.active_tab_id
            .as_ref()
            .and_then(|id| self.tabs.iter().find(|t| &t.id == id))
    }

    pub fn get_tab(&self, id: &str) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn get_tab_mut(&mut self, id: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    fn touch_active_tab(&mut self, now: i64) {
        if let Some(active_id) = self.active_tab_id.as_deref() {
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == active_id) {
                tab.last_active_at = now;
            }
        }
    }

    pub fn new_tab(&mut self, url: Option<&str>) -> &Tab {
        let now = chrono::Utc::now().timestamp_millis();
        self.touch_active_tab(now);
        let ws_id = self.active_workspace_id.clone();
        let url = url.unwrap_or(Tab::new_tab_url());
        let tab = Tab::new(ws_id, url);
        let id = tab.id.clone();
        self.tabs.push(tab);
        self.active_tab_id = Some(id);
        self.tabs.last().unwrap()
    }

    /// Keep successive background links together in click order, before unrelated tabs.
    pub fn open_link(&mut self, url: &str, foreground: bool) -> Option<&Tab> {
        let pos = self
            .tabs
            .iter()
            .position(|t| Some(&t.id) == self.active_tab_id.as_ref())?;
        let opener = &self.tabs[pos];
        // Pinned tabs display first regardless of storage order.
        let mut index = if opener.pinned { 0 } else { pos + 1 };
        for (i, tab) in self.tabs.iter().enumerate().skip(index) {
            if tab.workspace_id != opener.workspace_id || tab.pinned {
                continue;
            }
            if foreground || tab.opener_id.as_ref() != Some(&opener.id) {
                index = i;
                break;
            }
            index = i + 1;
        }
        let mut tab = Tab::new(opener.workspace_id.clone(), url);
        tab.opener_id = Some(opener.id.clone());
        if foreground {
            self.touch_active_tab(tab.created_at);
            self.active_tab_id = Some(tab.id.clone());
        }
        self.tabs.insert(index, tab);
        self.tabs.get(index)
    }

    /// Opens a page's new window in a workspace that uses the same profile as that page, which may
    /// be in the background by now. None when its last workspace is gone.
    pub fn new_tab_in_profile(&mut self, url: &str, incognito: bool) -> Option<&Tab> {
        if self.active_workspace()?.is_incognito == incognito {
            return Some(self.new_tab(Some(url)));
        }
        let ws_id = self
            .tabs
            .iter()
            .filter(|t| self.tab_is_incognito(&t.id) == incognito)
            .max_by_key(|t| t.last_active_at)?
            .workspace_id
            .clone();
        self.tabs.push(Tab::new(ws_id, url));
        self.tabs.last()
    }

    pub fn close_tab(&mut self, id: &str) -> Option<Tab> {
        let pos = self.tabs.iter().position(|t| t.id == id)?;
        let incognito = self.tab_is_incognito(id);
        let tab = self.tabs.remove(pos);

        if !tab.is_neura_page() {
            let closed = &mut self.closed_tabs[usize::from(incognito)];
            closed.push_front(tab.url.clone());
            closed.truncate(MAX_CLOSED_TABS);
        }

        let ws_id = self.active_workspace_id.as_str();
        let closing_active = self.active_tab_id.as_deref() == Some(id);
        let ws_count = self.tabs.iter().filter(|t| t.workspace_id == ws_id).count();
        if ws_count == 0 {
            let new_tab = Tab::new(self.active_workspace_id.clone(), Tab::new_tab_url());
            let new_id = new_tab.id.clone();
            self.tabs.push(new_tab);
            self.active_tab_id = Some(new_id);
        } else if closing_active {
            let new_idx = pos.saturating_sub(1).min(ws_count - 1);
            if let Some(next_id) = self
                .tabs
                .iter()
                .filter(|t| t.workspace_id == ws_id)
                .nth(new_idx)
                .map(|t| t.id.clone())
            {
                self.active_tab_id = Some(next_id);
            }
        }

        Some(tab)
    }

    pub fn switch_tab(&mut self, id: &str) -> bool {
        let Some(target_idx) = self.tabs.iter().position(|t| t.id == id) else {
            return false;
        };
        let now = chrono::Utc::now().timestamp_millis();
        self.touch_active_tab(now);
        self.tabs[target_idx].last_active_at = now;
        self.active_tab_id = Some(id.to_string());
        true
    }

    /// The last tab closed in this kind of workspace: Incognito addresses never open outside it.
    pub fn reopen_closed_tab(&mut self) -> Option<String> {
        let incognito = self.active_workspace().is_some_and(|w| w.is_incognito);
        self.closed_tabs[usize::from(incognito)].pop_front()
    }

    pub fn sleep_tab(&mut self, id: &str) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.sleeping = true;
        }
    }

    pub fn discard_tab(&mut self, id: &str) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            mark_tab_discarded(tab);
        }
    }

    pub fn discard_inactive_web_tabs(&mut self) {
        let active = self.active_tab_id.as_deref();
        for tab in &mut self.tabs {
            if active != Some(tab.id.as_str()) && !tab.is_neura_page() && tab.legacy.is_none() {
                mark_tab_discarded(tab);
            }
        }
    }

    pub fn wake_tab(&mut self, id: &str) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.sleeping = false;
            tab.discarded = false;
            tab.last_active_at = chrono::Utc::now().timestamp_millis();
        }
    }

    pub fn pin_tab(&mut self, id: &str, pinned: bool) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.pinned = pinned;
        }
    }

    /// Move `id` to sit right before `before` in the tab list (or to the end of its workspace
    /// when `before` is None / not found). The display sorts pinned tabs first, so reordering
    /// stays within a tab's own pinned/regular group.
    pub fn move_tab(&mut self, id: &str, before: Option<&str>) {
        let Some(from) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let tab = self.tabs.remove(from);
        let insert_at = before
            .and_then(|bid| self.tabs.iter().position(|t| t.id == bid))
            .unwrap_or(self.tabs.len());
        self.tabs.insert(insert_at, tab);
    }

    pub fn visit_tab(&mut self, id: &str, url: &str, title: &str) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            let new_title = if title.is_empty() { url } else { title };
            let keep = might_keep_real_title(new_title, &tab.title) && same_page_url(&tab.url, url);
            if tab.url != url {
                push_nav_url(&mut tab.back_stack, &tab.url);
                tab.forward_stack.clear();
            }
            tab.url = url.to_string();
            if !keep {
                tab.title = new_title.to_string();
            }
            tab.status = crate::browser::tab::TabStatus::Complete;
            tab.last_active_at = chrono::Utc::now().timestamp_millis();
            tab.sync_nav_flags();
        }
    }

    pub fn replace_tab_nav(&mut self, id: &str, url: &str, title: &str) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            let keep = !title.is_empty()
                && might_keep_real_title(title, &tab.title)
                && same_page_url(&tab.url, url);
            tab.url = url.to_string();
            if title.is_empty() {
                if tab.title.is_empty() || tab.title == "New Tab" || is_url_like(&tab.title) {
                    tab.title = url.to_string();
                }
            } else if !keep {
                tab.title = title.to_string();
            }
            tab.status = crate::browser::tab::TabStatus::Complete;
            tab.last_active_at = chrono::Utc::now().timestamp_millis();
            tab.sync_nav_flags();
        }
    }

    pub fn go_back(&mut self, id: &str) -> Option<String> {
        let tab = self.tabs.iter_mut().find(|t| t.id == id)?;
        let target = tab.back_stack.pop()?;
        push_nav_url(&mut tab.forward_stack, &tab.url);
        tab.url = target.clone();
        tab.title = target.clone();
        tab.status = crate::browser::tab::TabStatus::Loading;
        tab.last_active_at = chrono::Utc::now().timestamp_millis();
        tab.sync_nav_flags();
        Some(target)
    }

    pub fn go_forward(&mut self, id: &str) -> Option<String> {
        let tab = self.tabs.iter_mut().find(|t| t.id == id)?;
        let target = tab.forward_stack.pop()?;
        push_nav_url(&mut tab.back_stack, &tab.url);
        tab.url = target.clone();
        tab.title = target.clone();
        tab.status = crate::browser::tab::TabStatus::Loading;
        tab.last_active_at = chrono::Utc::now().timestamp_millis();
        tab.sync_nav_flags();
        Some(target)
    }

    pub fn set_tab_loading(&mut self, id: &str, loading: bool) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.status = if loading {
                crate::browser::tab::TabStatus::Loading
            } else {
                crate::browser::tab::TabStatus::Complete
            };
        }
    }

    pub fn tabs_json(&self) -> String {
        let tabs = self.active_workspace_tabs();
        serde_json::to_string(&tabs).unwrap_or_default()
    }

    pub fn workspaces_json(&self) -> String {
        serde_json::to_string(&self.workspaces).unwrap_or_default()
    }

    pub fn state_json(&self) -> String {
        let active_tab = self.active_tab();
        serde_json::to_string(&serde_json::json!({
            "tabs": self.active_workspace_tabs(),
            "workspaces": self.workspaces,
            "active_tab_id": self.active_tab_id,
            "active_workspace_id": self.active_workspace_id,
            "active_url": active_tab.map(|t| t.url.as_str()).unwrap_or(""),
            "active_title": active_tab.map(|t| t.title.as_str()).unwrap_or(""),
            "can_go_back": active_tab.map(|t| t.can_go_back).unwrap_or(false),
            "can_go_fwd": active_tab.map(|t| t.can_go_forward).unwrap_or(false),
            "is_loading": active_tab.map(|t| t.status == crate::browser::tab::TabStatus::Loading).unwrap_or(false),
        })).unwrap_or_default()
    }
}

fn push_nav_url(stack: &mut Vec<String>, url: &str) {
    if url.trim().is_empty() {
        return;
    }
    if stack.last().map(|last| last == url).unwrap_or(false) {
        return;
    }
    stack.push(url.to_string());
    if stack.len() > MAX_NAV_STACK {
        stack.remove(0);
    }
}

fn mark_tab_discarded(tab: &mut Tab) {
    tab.sleeping = true;
    tab.discarded = true;
    tab.status = crate::browser::tab::TabStatus::Complete;
    tab.is_audio_playing = false;
    tab.is_media_active = false;
    tab.native_audio = false;
}

fn is_url_like(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

fn same_page_url(a: &str, b: &str) -> bool {
    if a.trim_end_matches('/') == b.trim_end_matches('/') {
        return true;
    }
    let (Ok(ua), Ok(ub)) = (url::Url::parse(a), url::Url::parse(b)) else {
        return false;
    };
    let host_of = |u: &url::Url| {
        u.host_str()
            .unwrap_or("")
            .trim_start_matches("www.")
            .to_ascii_lowercase()
    };
    let ha = host_of(&ua);
    !ha.is_empty()
        && ha == host_of(&ub)
        && ua.path().trim_end_matches('/') == ub.path().trim_end_matches('/')
        && ua.query() == ub.query()
}

fn might_keep_real_title(new_title: &str, current: &str) -> bool {
    is_url_like(new_title) && !current.is_empty() && !is_url_like(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active_id(tabs: &TabManager) -> String {
        tabs.active_tab_id.clone().unwrap()
    }

    #[test]
    fn link_tabs_keep_click_order_and_focus() {
        let mut tabs = TabManager::new();
        let source = active_id(&tabs);
        tabs.new_tab(Some("other"));
        tabs.switch_tab(&source);
        tabs.open_link("first", false).unwrap();
        tabs.open_link("second", false).unwrap();
        assert_eq!(active_id(&tabs), source);
        let front = tabs.open_link("front", true).unwrap().id.clone();
        assert_eq!(active_id(&tabs), front);
        let urls: Vec<_> = tabs
            .active_workspace_tabs()
            .into_iter()
            .map(|t| t.url.as_str())
            .collect();
        assert_eq!(
            urls,
            [Tab::new_tab_url(), "front", "first", "second", "other"]
        );
    }

    #[test]
    fn links_from_pinned_tabs_start_after_the_pinned_section() {
        let mut tabs = TabManager::new();
        let source = tabs.new_tab(Some("source")).id.clone();
        tabs.pin_tab(&source, true);
        tabs.open_link("first", false).unwrap();
        tabs.open_link("second", false).unwrap();
        let urls: Vec<_> = tabs
            .active_workspace_tabs()
            .into_iter()
            .map(|t| t.url.as_str())
            .collect();
        assert_eq!(urls, ["source", "first", "second", Tab::new_tab_url()]);
        assert_eq!(active_id(&tabs), source);
    }

    #[test]
    fn pinned_opener_keeps_links_in_its_workspace() {
        let mut tabs = TabManager::new();
        let source = active_id(&tabs);
        tabs.pin_tab(&source, true);
        let other = tabs.add_workspace("private", true, None).id.clone();
        tabs.open_link("one", false).unwrap();
        tabs.add_workspace("third", false, None);
        tabs.new_tab(Some("unrelated"));
        tabs.switch_tab(&source);
        tabs.open_link("two", false).unwrap();
        let urls: Vec<_> = tabs
            .active_workspace_tabs()
            .into_iter()
            .map(|t| t.url.as_str())
            .collect();
        assert_eq!(urls, [Tab::new_tab_url(), "one", "two", "unrelated"]);
        assert_eq!(tabs.workspace_tabs(&other).count(), 1);
    }

    #[test]
    fn discard_tab_clears_live_flags() {
        let mut tabs = TabManager::new();
        let id = active_id(&tabs);
        tabs.set_tab_loading(&id, true);
        if let Some(tab) = tabs.get_tab_mut(&id) {
            tab.is_audio_playing = true;
            tab.is_media_active = true;
            tab.native_audio = true;
        }
        tabs.discard_tab(&id);
        let tab = tabs.get_tab(&id).unwrap();
        assert!(tab.sleeping);
        assert!(tab.discarded);
        assert_eq!(tab.status, crate::browser::tab::TabStatus::Complete);
        assert!(!tab.is_audio_playing);
        assert!(!tab.is_media_active);
        assert!(!tab.native_audio);
    }

    #[test]
    fn discard_inactive_web_tabs_marks_only_background_web_tabs() {
        let mut tabs = TabManager::new();
        let neura_id = active_id(&tabs);
        let main_ws = tabs.active_workspace_id.clone();

        let other_ws = tabs.add_workspace("Work", false, None).id.clone();
        tabs.switch_workspace(&other_ws);
        let other_ws_web = tabs.new_tab(Some("https://work.example")).id.clone();

        tabs.switch_workspace(&main_ws);
        let pinned_web = tabs.new_tab(Some("https://pinned.example")).id.clone();
        tabs.pin_tab(&pinned_web, true);
        let legacy_web = tabs.new_tab(Some("https://legacy.example")).id.clone();
        tabs.get_tab_mut(&legacy_web).unwrap().legacy = Some(uuid::Uuid::new_v4());
        let bg_web = tabs.new_tab(Some("https://bg.example")).id.clone();
        let active_web = tabs.new_tab(Some("https://active.example")).id.clone();

        tabs.discard_inactive_web_tabs();

        let active = tabs.get_tab(&active_web).unwrap();
        assert!(!active.sleeping && !active.discarded);

        for id in [&bg_web, &pinned_web, &other_ws_web] {
            let tab = tabs.get_tab(id).unwrap();
            assert!(tab.sleeping && tab.discarded, "expected {id} discarded");
        }

        let neura = tabs.get_tab(&neura_id).unwrap();
        assert!(!neura.sleeping && !neura.discarded);

        let legacy = tabs.get_tab(&legacy_web).unwrap();
        assert!(!legacy.sleeping && !legacy.discarded);

        tabs.wake_tab(&bg_web);
        let woke = tabs.get_tab(&bg_web).unwrap();
        assert!(!woke.sleeping && !woke.discarded);
    }

    #[test]
    fn visit_tab_tracks_back_and_forward() {
        let mut tabs = TabManager::new();
        let id = active_id(&tabs);

        tabs.visit_tab(&id, "https://example.com", "");
        tabs.visit_tab(&id, "https://neuraspheres.com", "");

        let tab = tabs.get_tab(&id).unwrap();
        assert!(tab.can_go_back);
        assert!(!tab.can_go_forward);

        let back = tabs.go_back(&id).unwrap();
        assert_eq!(back, "https://example.com");

        let tab = tabs.get_tab(&id).unwrap();
        assert!(tab.can_go_back);
        assert!(tab.can_go_forward);

        let forward = tabs.go_forward(&id).unwrap();
        assert_eq!(forward, "https://neuraspheres.com");

        let tab = tabs.get_tab(&id).unwrap();
        assert!(tab.can_go_back);
        assert!(!tab.can_go_forward);
    }

    #[test]
    fn first_page_can_go_back_to_newtab() {
        let mut tabs = TabManager::new();
        let id = active_id(&tabs);

        tabs.visit_tab(&id, "https://example.com", "");

        let tab = tabs.get_tab(&id).unwrap();
        assert_eq!(tab.back_stack, vec!["neura://newtab"]);
        assert!(tab.can_go_back);

        let back = tabs.go_back(&id).unwrap();
        assert_eq!(back, "neura://newtab");
    }

    #[test]
    fn repeated_url_does_not_duplicate_history() {
        let mut tabs = TabManager::new();
        let id = active_id(&tabs);

        tabs.visit_tab(&id, "https://example.com", "");
        tabs.visit_tab(&id, "https://example.com", "");

        let tab = tabs.get_tab(&id).unwrap();
        assert_eq!(tab.back_stack.len(), 1);
        assert!(!tab.can_go_forward);
    }

    #[test]
    fn replace_tab_nav_does_not_add_back_entry() {
        let mut tabs = TabManager::new();
        let id = active_id(&tabs);

        tabs.visit_tab(&id, "https://youtube.com", "");
        tabs.replace_tab_nav(&id, "https://www.youtube.com", "YouTube");

        let tab = tabs.get_tab(&id).unwrap();
        assert_eq!(tab.back_stack, vec!["neura://newtab"]);
        assert_eq!(tab.url, "https://www.youtube.com");
        assert!(tab.can_go_back);
        assert!(!tab.can_go_forward);
    }

    #[test]
    fn youtube_video_back_returns_to_youtube_home() {
        let mut tabs = TabManager::new();
        let id = active_id(&tabs);

        tabs.visit_tab(&id, "https://www.youtube.com", "YouTube");
        tabs.visit_tab(&id, "https://www.youtube.com/watch?v=abc", "Video");

        let back = tabs.go_back(&id).unwrap();
        assert_eq!(back, "https://www.youtube.com");

        let tab = tabs.get_tab(&id).unwrap();
        assert_eq!(
            tab.forward_stack,
            vec!["https://www.youtube.com/watch?v=abc"]
        );
    }

    #[test]
    fn adopt_workspaces_keeps_saved_color_and_rehomes_startup_tab() {
        let mut tabs = TabManager::new();
        let mut main = Workspace::default();
        main.accent_color = "#3b82f6".to_string();
        let main_id = main.id.clone();

        tabs.adopt_workspaces(vec![main, Workspace::new("Work", false, None)]);

        assert_eq!(tabs.active_workspace_id, main_id);
        assert_eq!(tabs.active_workspace().unwrap().accent_color, "#3b82f6");
        assert!(tabs.tabs.iter().all(|t| t.workspace_id == main_id));

        tabs.adopt_workspaces(Vec::new());
        assert_eq!(tabs.workspaces.len(), 2);
    }

    #[test]
    fn workspace_tab_counts_include_inactive_workspaces() {
        let mut tabs = TabManager::new();
        let main_id = tabs.active_workspace_id.clone();
        let work_id = tabs.add_workspace("Work", false, None).id.clone();

        tabs.switch_workspace(&main_id);
        tabs.new_tab(Some("https://neuraspheres.com"));
        tabs.switch_workspace(&work_id);
        tabs.new_tab(Some("https://example.com"));

        let counts = tabs.workspace_tab_counts();
        assert_eq!(counts.get(&main_id), Some(&2));
        assert_eq!(counts.get(&work_id), Some(&2));
    }

    #[test]
    fn closed_tabs_reopen_only_in_the_same_kind_of_workspace() {
        let mut tabs = TabManager::new();
        let main = tabs.active_workspace_id.clone();
        let normal = tabs.new_tab(Some("https://normal.test")).id.clone();
        tabs.close_tab(&normal);
        let private = tabs.add_workspace("Incognito", true, None).id.clone();
        tabs.switch_workspace(&private);
        // More than the list holds: they must not push the normal one out either.
        for _ in 0..=MAX_CLOSED_TABS {
            let secret = tabs.new_tab(Some("https://secret.test")).id.clone();
            tabs.close_tab(&secret);
        }

        tabs.switch_workspace(&main);
        assert_eq!(
            tabs.reopen_closed_tab().as_deref(),
            Some("https://normal.test")
        );
        assert_eq!(tabs.reopen_closed_tab(), None);
        tabs.switch_workspace(&private);
        assert_eq!(
            tabs.reopen_closed_tab().as_deref(),
            Some("https://secret.test")
        );
    }

    #[test]
    fn new_windows_stay_in_the_profile_that_opened_them() {
        let mut tabs = TabManager::new();
        let main = tabs.active_workspace_id.clone();
        assert!(tabs.new_tab_in_profile("https://gone.test", true).is_none());

        let private = tabs.add_workspace("Incognito", true, None).id.clone();
        let before = tabs.active_tab_id.clone();
        let tab = tabs.new_tab_in_profile("https://a.test", true).unwrap();
        assert_eq!(tab.workspace_id, private);
        assert_eq!(tabs.active_tab_id, before);
        assert_eq!(tabs.active_workspace_id, main);

        let tab = tabs.new_tab_in_profile("https://b.test", false).unwrap();
        assert_eq!(tab.workspace_id, main);
        let id = tab.id.clone();
        assert_eq!(tabs.active_tab_id, Some(id));
    }

    #[test]
    fn switching_away_refreshes_departing_tab_last_active_at() {
        let mut tabs = TabManager::new();
        let tab_a = active_id(&tabs);
        let tab_b = tabs.new_tab(Some("https://example.com")).id.clone();

        // Simulate working inside tab_b for a long time without navigating.
        tabs.get_tab_mut(&tab_b).unwrap().last_active_at = 1000;
        assert!(tabs.switch_tab(&tab_a));
        assert!(tabs.get_tab(&tab_b).unwrap().last_active_at > 1000);

        // Creating a new tab from tab_a must also refresh tab_a's timestamp.
        tabs.get_tab_mut(&tab_a).unwrap().last_active_at = 1000;
        let _tab_c = tabs.new_tab(Some("https://example.org")).id.clone();
        assert!(tabs.get_tab(&tab_a).unwrap().last_active_at > 1000);

        // Switching workspaces must refresh the departing workspace's active tab too.
        let work_ws = tabs.add_workspace("Work", false, None).id.clone();
        let current_before_ws = active_id(&tabs);
        tabs.get_tab_mut(&current_before_ws).unwrap().last_active_at = 1000;
        assert!(tabs.switch_workspace(&work_ws));
        assert!(tabs.get_tab(&current_before_ws).unwrap().last_active_at > 1000);
    }

    #[test]
    fn replace_tab_nav_preserves_real_title_across_redirects_and_reloads() {
        let mut tabs = TabManager::new();
        let id = active_id(&tabs);

        tabs.visit_tab(&id, "https://threads.com", "Threads");
        // Empty title on reload or redirect keeps the existing real title.
        tabs.replace_tab_nav(&id, "https://www.threads.com/login", "");
        assert_eq!(tabs.get_tab(&id).unwrap().title, "Threads");

        // Canonical www. redirect passing the URL as title also keeps the real title.
        tabs.visit_tab(&id, "https://threads.com", "Threads");
        tabs.replace_tab_nav(&id, "https://www.threads.com/", "https://www.threads.com/");
        assert_eq!(tabs.get_tab(&id).unwrap().title, "Threads");

        // If the tab only had a URL fallback title, empty title updates it to the new URL.
        let url_only_id = tabs.new_tab(None).id.clone();
        tabs.visit_tab(&url_only_id, "https://threads.com", "");
        tabs.replace_tab_nav(&url_only_id, "https://www.threads.com/", "");
        assert_eq!(
            tabs.get_tab(&url_only_id).unwrap().title,
            "https://www.threads.com/"
        );
    }
}
