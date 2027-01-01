#[derive(Clone, Copy, Default)]
pub(crate) struct ChromeRows {
    pub tabs: u32,
    pub toolbar: u32,
    bookmarks: u32,
}

impl ChromeRows {
    pub fn for_settings(settings: &crate::config::AppSettings, is_new_tab: bool) -> Self {
        use crate::config::TabLayout;
        let (tabs, toolbar) = match settings.appearance.tab_layout {
            TabLayout::Horizontal if settings.tabs.compact_tabs => (30, 32),
            TabLayout::Horizontal => (40, 44),
            TabLayout::Vertical => (0, 44),
        };
        let show_bookmarks = settings.appearance.show_bookmarks_bar
            && (!settings.appearance.bookmarks_bar_new_tab_only || is_new_tab);
        Self {
            tabs,
            toolbar,
            bookmarks: if show_bookmarks { 30 } else { 0 },
        }
    }

    pub fn for_state(state: &crate::app::AppState) -> Self {
        let is_new_tab = state
            .tab_manager
            .active_tab()
            .map(|tab| tab.is_new_tab())
            .unwrap_or(true);
        Self::for_settings(&state.settings, is_new_tab)
    }

    pub fn total(self) -> u32 {
        self.tabs + self.toolbar + self.bookmarks
    }
}

pub fn chrome_html() -> String {
    chrome_html_str().to_string()
}

pub fn chrome_html_str() -> &'static str {
    use std::sync::OnceLock;
    static CACHED: OnceLock<String> = OnceLock::new();
    CACHED.get_or_init(|| {
        let logo = crate::ui::assets::logo_data_url();
        let logo_text_white = crate::ui::assets::logo_text_white_data_url();
        let logo_text_black = crate::ui::assets::logo_text_black_data_url();
        let google_sans = crate::ui::assets::google_sans_font_data_url();
        let version = crate::version::APP_VERSION;
        let engine = wry::webview_version().unwrap_or_else(|_| "unknown".into());
        let html = include_str!("chrome.html");
        replace_placeholders(
            html,
            &[
                ("__LOGO_URL__", logo),
                (
                    "__ASSISTANT_MARK__",
                    include_str!("../../public/ventus-assistant.svg"),
                ),
                ("__LOGO_TEXT_WHITE__", logo_text_white),
                ("__LOGO_TEXT_BLACK__", logo_text_black),
                ("__GOOGLE_SANS_WOFF2__", google_sans),
                ("__APP_VERSION__", version),
                ("__ENGINE_VERSION__", engine.as_str()),
            ],
        )
    })
}

fn replace_placeholders(template: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 220_000);
    let bytes = template.as_bytes();
    let mut i = 0;
    let mut last = 0;
    while i + 2 <= bytes.len() {
        if bytes[i] == b'_' && bytes[i + 1] == b'_' {
            let rest = &template[i..];
            if let Some((needle, value)) = pairs.iter().find(|(k, _)| rest.starts_with(*k)) {
                out.push_str(&template[last..i]);
                out.push_str(value);
                i += needle.len();
                last = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&template[last..]);
    out
}

#[cfg(test)]
mod tests {
    // A CRLF checkout would otherwise break the assertions that span lines.
    fn chrome_html() -> &'static str {
        static NORMALIZED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        NORMALIZED
            .get_or_init(|| super::chrome_html_str().replace("\r\n", "\n"))
            .as_str()
    }

    #[test]
    fn inline_handlers_never_quote_escaped_values() {
        let html = chrome_html();
        // The HTML parser turns &#39; back into ' before an inline handler runs.
        assert!(
            !html.contains("'${esc"),
            "use jsArg() for inline handler arguments"
        );
        assert!(html.contains("${escHtml(host)}</span>"));
        assert!(html.contains("removeAdBlockException(${jsArg(host)})"));
        assert!(!html.contains("div.innerHTML = String(text"));
    }

    #[test]
    fn assistant_mark_is_embedded_once_and_shared() {
        let html = chrome_html();
        assert!(!html.contains("__ASSISTANT_MARK__"));
        for id in ["va-fold", "va-star"] {
            assert_eq!(html.matches(&format!(r#"id="{id}""#)).count(), 1);
            assert!(html.matches(&format!("href=\"#{id}\"")).count() >= 4);
        }
    }

    #[test]
    fn secure_dns_options_match_supported_provider_ids() {
        let html = chrome_html();
        for expected in [
            r#"<option value="system">Current service provider (OS Default)</option>"#,
            r#"<option value="cloudflare">Cloudflare 1.1.1.1</option>"#,
            r#"<option value="cloudflare_malware">Cloudflare Malware Protection</option>"#,
            r#"<option value="cloudflare_family">Cloudflare Family Protection</option>"#,
            r#"<option value="google">Google Public DNS</option>"#,
            r#"<option value="opendns">OpenDNS</option>"#,
            r#"<option value="opendns_family">OpenDNS FamilyShield</option>"#,
            r#"<option value="custom">Custom DoH Endpoint</option>"#,
        ] {
            assert!(
                html.contains(expected),
                "missing Secure DNS option: {expected}"
            );
        }
    }

    #[test]
    fn secure_dns_copy_no_longer_promises_restart() {
        let html = chrome_html();
        assert!(html.contains("Ventus stays open; active web pages refresh to use DNS changes."));
        assert!(!html.contains("Ventus restarts after DNS changes"));
    }

    #[test]
    fn ai_attachment_picker_is_wired() {
        let html = chrome_html();
        assert!(html.contains("onclick=\"pickAiAttachments()\""));
        assert!(html.contains("send('PickAiAttachments')"));
        assert!(html.contains("send('RemoveAiAttachment', {id})"));
        assert!(!html.contains("Media attachments are not available yet"));
    }

    #[test]
    fn spotlight_keeps_predicted_search_rows() {
        let html = chrome_html();
        assert!(!html.contains("if (isSearch && item.predicted) continue;"));
        assert!(html.contains("group: 'Search suggestions'"));
    }

    /// A blur on the element around the card would hide the page from the card's own glass.
    #[test]
    fn spotlight_glass_is_not_inside_another_blur() {
        let html = chrome_html();
        let rule = |start: &str| {
            let from = html.find(start).unwrap() + start.len();
            &html[from..from + html[from..].find('}').unwrap()]
        };
        for around in [
            "\n#tab-spotlight-overlay{",
            "\n#tab-spotlight-overlay.open{",
        ] {
            let rule = rule(around);
            assert!(!rule.contains("filter") && !rule.contains("animation"));
        }
        assert!(rule("\n#tab-spotlight-overlay::before{").contains("backdrop-filter"));
    }

    #[test]
    fn onboarding_includes_ecosia_search_engine() {
        let html = chrome_html();
        assert!(html.contains("id=\"ob-engine-ecosia\""));
        assert!(html.contains("obSelectEngine('ecosia',this)"));
    }

    #[test]
    fn address_bar_disables_spellcheck() {
        let html = chrome_html();
        assert!(html.contains(
            r#"<input id="url-input" type="text" placeholder="Search or enter a URL" autocomplete="off" autocapitalize="off" autocorrect="off" spellcheck="false""#
        ));
    }

    #[test]
    fn phrase_suggestions_stay_list_only() {
        let html = chrome_html();
        assert!(html.contains("group: 'Search suggestions'"));
        assert!(!html.contains("function inlineQueryCandidates"));
        assert!(!html.contains("function inlineQueryText"));
    }

    #[test]
    fn suggestions_stay_visible_while_refreshing() {
        let html = chrome_html();
        assert!(html.contains("function matchingSearchSuggestions(q)"));
        assert!(html.contains("if (q.length === 1) return;"));
        assert!(html.contains("matching.length >= SEARCH_SUGGESTION_REUSE_MIN"));
        assert!(html.contains("if (next.length) searchSuggestions = next;"));
        assert!(!html.contains(
            "searchSuggestionId += 1;\n  searchSuggestions = [];\n  const q = String(raw || '').trim();"
        ));
    }

    #[test]
    fn address_suggestions_attach_under_address_bar() {
        let html = chrome_html();
        assert!(!html.contains("suggestions-detached"));
        assert!(!html.contains("#url-suggestions.detached"));
        assert!(!html.contains("panel.classList.toggle('detached', bookmarksVisible)"));
        assert!(html.contains(
            "document.addEventListener('dragstart', function(e) {\n  hideSuggestions();"
        ));
    }

    #[test]
    fn bookmark_folder_icons_toggle_the_modal() {
        let html = chrome_html();
        assert!(html.contains("openFolderModal(${jsArg(f.id)},this)"));
        assert!(html.contains(
            "if (_fmPanels.length && _fmPanels[0].id === folderId) { closeFolderModal(); return; }"
        ));
    }

    #[test]
    fn context_actions_clear_the_menu_before_running() {
        let html = chrome_html();
        assert!(html.contains("onclick=\"runCtxAction(${i})\""));
        assert!(html.contains(
            "const action = _ctxActions[idx];\n  _hideCtxMenu();\n  if (action) action();"
        ));
        assert!(html.contains("menu.replaceChildren();\n  _ctxActions = [];"));
    }

    #[test]
    fn context_menu_search_for_uses_clean_closing_quote() {
        let html = chrome_html();
        assert!(html.contains("item('search_text', `Search for “${shortText}”`);"));
        assert!(!html.contains("â€"));
    }

    #[test]
    fn folder_bookmark_new_tab_closes_the_folder() {
        let html = chrome_html();
        assert!(html.contains("closeFolderModal(); openLinkInNewTab(bm.url);"));
    }

    #[test]
    fn wallpaper_sources_use_curated_providers() {
        let html = chrome_html();
        assert!(html.contains("https://bing.biturl.top/?resolution=1920"));
        assert_eq!(
            html.matches("https://images.unsplash.com/photo-").count(),
            20
        );
        assert!(!html.contains("NT_FALLBACK_PHOTOS"));
        assert!(!html.contains("picsum.photos"));
        assert!(!html.contains("WallpaperDebug"));
    }

    #[test]
    fn horizontal_add_opens_newtab_without_changing_vertical_add() {
        let html = chrome_html();
        assert!(html.contains(
            "const H_TAB_ADD = `<button class=\"horizontal-new-tab\" onclick=\"send('NewTab')\""
        ));
        assert!(html.contains("class=\"sidebar-brand-add\" onclick=\"openNewTabSpotlight()\""));
    }

    #[test]
    fn internal_newtab_tabs_can_start_reorder_drag() {
        let html = chrome_html();
        assert!(html.contains("const isTabDragSource = el.classList.contains('tab-item');"));
        assert!(html.contains("if (!isTabDragSource && (!url || url.startsWith('neura://')))"));
        assert!(html.contains("e.dataTransfer.setData('application/x-ventus-tab', dragId);"));
        assert!(html.contains("if (url && !url.startsWith('neura://'))"));
    }

    #[test]
    fn bookmarks_bar_new_tab_only_hides_row_off_new_tab() {
        let mut settings = crate::config::AppSettings::default();
        assert_eq!(
            super::ChromeRows::for_settings(&settings, true).bookmarks,
            0
        );
        assert_eq!(
            super::ChromeRows::for_settings(&settings, false).bookmarks,
            0
        );

        settings.appearance.show_bookmarks_bar = true;
        settings.appearance.bookmarks_bar_new_tab_only = false;
        assert_eq!(
            super::ChromeRows::for_settings(&settings, true).bookmarks,
            30
        );
        assert_eq!(
            super::ChromeRows::for_settings(&settings, false).bookmarks,
            30
        );

        settings.appearance.bookmarks_bar_new_tab_only = true;
        assert_eq!(
            super::ChromeRows::for_settings(&settings, true).bookmarks,
            30
        );
        assert_eq!(
            super::ChromeRows::for_settings(&settings, false).bookmarks,
            0
        );
    }

    #[test]
    fn bookmarks_bar_new_tab_only_controls_are_wired() {
        let html = chrome_html();
        assert!(html.contains("id=\"toggle-bookmarks-bar-new-tab-only\""));
        assert!(html.contains("Only show bookmarks bar on new tab"));
        assert!(html.contains("Only show on new tab"));
        assert!(html.contains("Always show bookmarks bar"));
        assert!(html.contains(
            "if (e.target.closest('.bm-bar-item')) return;\n    e.preventDefault();\n    e.stopPropagation();"
        ));
    }

    #[test]
    fn performance_memory_saver_controls_are_wired() {
        let html = chrome_html();
        for expected in [
            r#"data-section="performance""#,
            r#"id="section-performance""#,
            r#"id="toggle-memory-saver-enabled""#,
            r#"data-mode="moderate""#,
            r#"data-mode="balanced""#,
            r#"data-mode="maximum""#,
            r#"id="perf-keep-site-input""#,
            r#"id="perf-keep-sites-list""#,
            ".tab-item.sleeping:not(.active) .tab-info",
            ".tab-item.sleeping:not(.active) .tab-favicon",
        ] {
            assert!(
                html.contains(expected),
                "missing Performance settings UI element: {expected}"
            );
        }
    }

    #[test]
    fn workspace_colors_and_switcher_actions_are_wired() {
        let html = chrome_html();
        for expected in [
            "--ws-color",
            "function wsAccent(ws)",
            ".ws-switcher-actions",
            r#"title="Edit workspace""#,
            r#"title="Delete workspace""#,
        ] {
            assert!(
                html.contains(expected),
                "missing workspace UI element: {expected}"
            );
        }
    }

    #[test]
    fn vertical_toolbar_url_area_uses_flex_flow() {
        let html = chrome_html();
        assert!(!html.contains("width:clamp(220px,calc(100vw - 560px),560px);"));
    }

    #[test]
    fn inline_autocomplete_supports_domain_label_matching() {
        let html = chrome_html();
        assert!(html.contains("function inlineTargetValue(input)"));
        assert!(html.contains("function matchesDomainSegment(query, url)"));
        assert!(html.contains("activeSuggestionIndex = 0;"));
    }

    #[test]
    fn history_popup_panel_is_wired_with_overlay_clipping() {
        let html = chrome_html();
        for expected in [
            r#"id="history-panel""#,
            r#"id="hist-panel-search""#,
            r#"id="hist-panel-list""#,
            r#"onclick="toggleHistoryPanel(event)""#,
            r#"id="sb-history-btn" onclick="toggleHistoryPanel(event,'sidebar')""#,
            "setChromeOverlayForEl('history', panel)",
            "clearChromeOverlay('history')",
            "closeHistoryPanel();openSettings('history')",
        ] {
            assert!(
                html.contains(expected),
                "missing History popup element/hook: {expected}"
            );
        }
    }

    #[test]
    fn vertical_active_tab_removes_left_accent_stripe() {
        let html = chrome_html();
        assert!(
            html.contains("#sb-page .tab-item.active{background:rgba(var(--ws-glow-rgb),0.16)}")
        );
        assert!(!html.contains("box-shadow:inset 2.5px 0 0 var(--ws-color)"));
    }

    #[test]
    fn light_theme_uses_neutral_surfaces_and_crisp_fields() {
        let html = chrome_html();
        assert!(html.contains("--bg:#fafafa;"));
        assert!(html.contains("--primary-btn-bg:#18181b;"));
        assert!(html.contains("color-scheme:light;"));
        assert!(!html.contains("rgba(30,40,100,"));
        assert!(!html.contains("--bg-hover:#eef0fd;"));
    }

    #[test]
    fn ai_sidebar_redesign_keeps_core_controls() {
        let html = chrome_html();
        for expected in [
            "class=\"ai-hero-badge\"",
            "class=\"ai-composer-bar\"",
            "id=\"ai-composer-context-label\"",
            "id=\"ai-page-fav\"",
            "onclick=\"toggleAi()\" title=\"Close AI sidebar\"",
        ] {
            assert!(
                html.contains(expected),
                "missing redesigned AI sidebar element: {expected}"
            );
        }
    }

    #[test]
    fn address_bar_preserves_partial_text_selection() {
        let html = chrome_html();
        assert!(html.contains(r#"<div id="address-bar" onclick="handleAddressBarClick(event)">"#));
        assert!(!html.contains(r#"<div id="address-bar" onclick="focusUrl()">"#));
        assert!(html.contains("function handleUrlMouseDown(e)"));
        assert!(html.contains("function handleUrlMouseUp(e)"));
    }

    #[test]
    fn update_modal_clips_to_rounded_panel_without_square_padding_box() {
        let html = chrome_html();
        assert!(html.contains("setChromeOverlayForEl('update-modal', panel)"));
        assert!(!html.contains("const padX = 40, padTop = 30, padBottom = 50;"));
        assert!(!html.contains(
            "setChromeOverlay('update-modal', {x:0, y:0, width:window.innerWidth, height:window.innerHeight})"
        ));
    }

    #[test]
    fn calendar_popup_replaces_native_date_picker_with_themed_overlay() {
        let html = chrome_html();
        for expected in [
            "input[type=\"date\"]::-webkit-calendar-picker-indicator{display:none}",
            ".vcal-menu{",
            "function openDateMenu(inp)",
            "setChromeOverlayForEl('date-menu', _calMenu)",
            "if (inside('.vsel-menu') || inside('.vcal-menu')) return;",
        ] {
            assert!(
                html.contains(expected),
                "missing custom calendar popup piece: {expected}"
            );
        }
    }

    #[test]
    fn horizontal_mode_uses_chromium_sized_tab_and_address_bar_fonts() {
        let html = chrome_html();
        assert!(html.contains("#app.tabs-horizontal #url-field{font-size:14px}"));
        assert!(html.contains(
            "#url-field{flex:1;min-width:0;height:100%;position:relative;display:flex;align-items:center;font-size:13px}"
        ));
        assert!(html.contains("font-size:inherit;outline:none;font-family:var(--font);"));
        assert!(html.contains("color:var(--text);font-size:inherit;font-family:var(--font);"));
        assert!(html.contains(
            "#app.compact-tabs:not(.tabs-horizontal) .tab-favicon{width:12px;height:12px}"
        ));
        assert!(html.contains("#app.compact-tabs:not(.tabs-horizontal) .tab-title{font-size:11px}"));
    }

    #[test]
    fn site_info_and_permission_popups_use_panel_open_animation() {
        let html = chrome_html();
        assert!(html.contains(
            "#site-info-popover.open{display:flex;animation:dlPanelIn .2s cubic-bezier(.16,1,.3,1)}"
        ));
        assert!(html.contains(
            "#perm-prompt.open{display:flex;animation:dlPanelIn .2s cubic-bezier(.16,1,.3,1)}"
        ));
    }

    #[test]
    fn settings_headers_and_close_button_stay_sticky_across_all_sections() {
        let html = chrome_html();
        assert!(html.contains(".settings-section-head{\n  position:sticky;top:0;"));
        assert!(html.contains("scroll-padding-top:96px;"));
        assert!(html.contains(
            "<div class=\"settings-main\">\n      <button class=\"settings-close\" onclick=\"closeSettings()\">"
        ));
        let section_count = html.matches("class=\"settings-section\"").count()
            + html.matches("class=\"settings-section active\"").count();
        let head_count = html
            .matches("<div class=\"settings-section-head\">")
            .count();
        assert!(section_count >= 16);
        assert_eq!(section_count, head_count);
    }

    #[test]
    fn workspace_glow_setting_is_wired_and_defaults_on() {
        let settings = crate::config::AppSettings::default();
        assert!(settings.appearance.workspace_glow);

        let html = chrome_html();
        for expected in [
            r#"<html lang="en" data-theme="dark" class="workspace-glow">"#,
            r#"id="toggle-workspace-glow""#,
            r#"onclick="toggleSetting('workspace_glow')""#,
            "html:not(.workspace-glow) #horizontal-tabs{background:var(--horizontal-tabs-bg)}",
            "html:not(.workspace-glow) #top-chrome{border-bottom-color:var(--chrome-border)}",
            "html:not(.workspace-glow) #sidebar::after{opacity:0}",
            "const wsGlow = ap.workspace_glow !== false;",
            "document.documentElement.classList.toggle('workspace-glow', wsGlow);",
            "setToggleEl('toggle-workspace-glow', app.workspace_glow !== false);",
        ] {
            assert!(
                html.contains(expected),
                "missing workspace glow setting hook: {expected}"
            );
        }
    }

    #[test]
    fn incognito_isolates_omnibox_learning_search_suggestions_and_tab_search() {
        let html = chrome_html();
        for expected in [
            "function isIncognitoWorkspace()",
            "if (isIncognitoWorkspace() || !searchSuggestionsEnabled() || !q || !engine || engine.id !== 'google')",
            "if (isIncognitoWorkspace() || Number(payload.id) !== searchSuggestionId) return;",
            "function recordOmniboxPick(url) {\n  if (!url || isIncognitoWorkspace()) return;",
            "function omniboxSetPref(url, opts) {\n  if (!url || isIncognitoWorkspace()) return;",
            "function recordSpotlightPick(url) {\n  if (isIncognitoWorkspace()) return;",
            "(!!wsIncog.get(t.workspace_id) === incog)",
            "function swapAiConversation(messages) {\n  if (tspAiMode) tspExitAiMode();\n  closeAiHistory();\n  emptyAiChat();",
            "if (tspAiSessionId && !turn.incognito && turn.a && turn.a.trim())",
        ] {
            assert!(
                html.contains(expected),
                "missing incognito isolation guard: {expected}"
            );
        }
    }

    #[test]
    fn native_dialog_wiring_and_security_invariants() {
        let html = chrome_html();
        for expected in [
            "setChromeOverlayForEl('native-dialog', el)",
            "clearChromeOverlay('native-dialog')",
            "function clearNativeDialogSensitiveInputs()",
            "send('ExternalProtocolDecision'",
            "send('ScriptDialogDecision'",
            "send('BasicAuthDecision'",
            "positionNativeDialog();",
        ] {
            assert!(
                html.contains(expected),
                "missing native dialog contract hook: {expected}"
            );
        }
        assert!(
            !html.contains("Proxy sign in"),
            "untrusted proxy title heuristic should not exist in chrome.html"
        );
        assert!(
            !html.contains("privateTrustWorkspace"),
            "duplicate incognito helper should stay consolidated into isIncognitoWorkspace"
        );
        // Ensure syncNativeDialog handles empty queue before same-reference short-circuit
        // so closing or forgetting the last dialog always removes `.open` and clears the overlay.
        assert!(
            html.contains(
                "if (!next) {\n    clearNativeDialogSensitiveInputs();\n    nativeDialogActive = null;\n    el.classList.remove('open');\n    clearChromeOverlay('native-dialog');\n    return;\n  }"
            ),
            "syncNativeDialog must close #native-dialog when queue becomes empty"
        );
    }

    #[test]
    fn address_load_canvas_clears_full_backing_buffer() {
        let html = chrome_html();
        assert!(html.contains(
            "ctx.setTransform(1, 0, 0, 1, 0, 0);\n  ctx.clearRect(0, 0, pw, ph);\n  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);"
        ));
        assert!(
            !html.contains("ctx.setTransform(dpr, 0, 0, dpr, 0, 0);\n  ctx.clearRect(0, 0, w, h);")
        );
    }

    #[test]
    fn download_progress_ring_contract_and_no_orphans() {
        let html = chrome_html();
        assert!(html.contains("@keyframes dl-ring-spin{"));
        assert!(html.contains(".dl-pi-ring.indeterminate{animation:dl-ring-spin "));
        assert!(
            html.contains("html.reduce-motion .dl-pi-ring.indeterminate{animation:dl-ring-spin ")
        );
        assert!(html.contains("pathLength=\"100\" stroke-dasharray=\"100\""));
        assert!(html.contains("function dlRowHtml(d)"));
        assert!(html.contains("function dlIsChecking(d)"));
        assert!(!html.contains(".dl-spin{"));
        assert!(!html.contains(".dl-pi-state.active{"));
    }

    #[test]
    fn horizontal_tabs_workspace_tint_spans_full_width() {
        let html = chrome_html();
        assert!(html.contains(
            "background:color-mix(in srgb,var(--ws-color) 18%,var(--horizontal-tabs-bg));"
        ));
        assert!(
            !html.contains("color-mix(in srgb,var(--ws-color) 6%,var(--horizontal-tabs-bg)) 42%")
        );
    }

    #[test]
    fn transparent_glass_setting_is_wired_and_defaults_off() {
        let settings = crate::config::AppSettings::default();
        assert!(!settings.appearance.transparent_glass);
        assert_eq!(settings.appearance.transparent_glass_opacity, 22);

        let html = chrome_html();
        for expected in [
            r#"id="toggle-transparent-glass""#,
            r#"onclick="toggleSetting('transparent_glass')""#,
            "html.transparent-glass #top-chrome{",
            "html.transparent-glass #horizontal-tabs{",
            "html.transparent-glass:not(.workspace-glow) #horizontal-tabs{",
            "html.transparent-glass #toolbar{",
            "html.transparent-glass #horizontal-tab-list .tab-item.active{--chrome-bg:var(--glass-tab-lift);background:linear-gradient(var(--glass-tab-sheen),var(--glass-tab-lift) 85%)}",
            "html.transparent-glass #sidebar{",
            "html.transparent-glass #app.sidebar-auto-hide #sidebar-still.on{opacity:1;transition:none}",
            "html.transparent-glass #ai-sidebar,",
            "--ai-text:var(--glass-text);",
            "html.transparent-glass #address-bar:not(:focus-within):not(.suggestions-open){",
            "html.transparent-glass #newtab-placeholder.nt-hide-background{",
            "html.transparent-glass #content-loading{",
            "html.transparent-glass #settings-panel{",
            "html.transparent-glass .settings-nav{",
            "html.transparent-glass .settings-main{",
            "--glass-toolbar-bg:rgba(10,12,16,0.22);",
            "--glass-newtab-bg:rgba(8,10,14,0.14);",
            "--glass-popup-bg:",
            "--glass-popup-shadow:",
            r#"id="glass-opacity-slider""#,
            r#"id="glass-preset-clear""#,
            r#"id="glass-preset-acrylic""#,
            "applyGlassOpacity",
            "preCapturePopupBlur",
            r#"id="popup-blur-stage""#,
            r#"#popup-blur-stage[data-source="chrome"] .popup-blur-tile{"#,
            "scheduleChromeBlurPreWarm",
            "html.transparent-glass #address-bar.suggestions-open,",
            "html.transparent-glass :is(#url-suggestions,#newtab-suggestions){",
            "#context-menu,#ctx-menu,#sb-ws-popover",
            "'suggestions'",
            "backdrop-filter:blur(28px) saturate(170%) brightness(.55);",
            r#"html.transparent-glass:not([data-theme="light"]) .hist-panel-fav:has(img){color:transparent}"#,
            "GLASS_BLUR_OWNERS",
            "syncPopupBlurStage",
            "const glass = !!ap.transparent_glass && !!state.glass_active;",
            "document.documentElement.classList.toggle('transparent-glass', glass);",
            "setToggleEl('toggle-transparent-glass', !!app.transparent_glass);",
        ] {
            assert!(
                html.contains(expected),
                "missing transparent glass hook: {expected}"
            );
        }

        let content_loading_pos = html
            .find("html.transparent-glass #content-loading{")
            .expect("content-loading glass rule missing");
        let content_loading_rule = &html[content_loading_pos..];
        let content_loading_end = content_loading_rule
            .find('}')
            .expect("content-loading glass rule closing brace missing");
        let content_loading_rule = &content_loading_rule[..content_loading_end];
        assert!(
            content_loading_rule.contains("left:var(--sidebar-w);"),
            "content-loading glass rule must offset left by --sidebar-w"
        );
        assert!(
            content_loading_rule.contains("background:var(--glass-newtab-bg);"),
            "content-loading glass rule must use --glass-newtab-bg"
        );

        assert!(
            html.contains("corner_alpha: Math.round(corner_alpha * (edge ? edge.alpha : 1)),"),
            "popup corners must blend over the real page at the popup's own opacity"
        );

        let content_area_pos = html
            .find(r#"id="content-area""#)
            .expect("content-area missing");
        for popup_id in [
            r#"id="context-menu""#,
            r#"id="url-suggestions""#,
            r#"id="more-menu""#,
            r#"id="download-panel""#,
            r#"id="history-panel""#,
        ] {
            let popup_pos = html.find(popup_id).expect("popup missing");
            assert!(
                popup_pos > content_area_pos,
                "{popup_id} must appear after #content-area so backdrop-filter blurs chrome pages"
            );
        }
    }

    #[test]
    fn address_bar_arrow_navigation_fills_input_and_restores_draft() {
        let html = chrome_html();
        for expected in [
            r#"onmousedown="handleNewtabMouseDown()""#,
            "commitSuggestionPreview(document.getElementById('url-suggestions'))",
            "commitSuggestionPreview(document.getElementById('newtab-suggestions'))",
            "if (wasFocused && isPreviewingSuggestion('url')) {",
            "function activeSuggestionQuery()",
            "send('OmniboxSuggest', {q: activeSuggestionQuery()});",
            "function suggestionFillText(item)",
            "(u.pathname !== '/' || u.hash ? u.pathname : '') + u.search + u.hash",
            "function restoreSuggestionDraft(target, input)",
            "if (!activeSuggestionTarget || isPreviewingSuggestion(activeSuggestionTarget)) return;",
            "(e.key === 'ArrowLeft' || e.key === 'ArrowRight' || e.key === 'Home' || e.key === 'End') && !e.altKey && isPreviewingSuggestion(target)",
            "e.preventDefault();\n      e.stopPropagation();\n      restoreSuggestionDraft(target, getSuggestionInput(target));",
            "el.scrollIntoView({ block: 'nearest' });",
            "if (input) target === 'url' ? input.blur() : (input.value = '');",
        ] {
            assert!(
                html.contains(expected),
                "missing arrow-key suggestion preview hook: {expected}"
            );
        }
    }

    #[test]
    fn address_bar_suggestion_click_does_not_double_navigate() {
        let html = chrome_html();
        assert!(
            !html.contains("el.addEventListener('click', () => chooseSuggestion(index));"),
            "suggestion click handler must stop propagation so data-nav-url does not fire NavigateFromOverlay too"
        );
        assert!(
            html.contains("!nav.classList.contains('suggestion-item')"),
            "handleDelegatedListClick must ignore .suggestion-item elements"
        );
    }

    #[test]
    fn set_content_blur_keeps_in_flight_flag_when_coalesced_retry_pending() {
        let html = chrome_html();
        assert!(
            html.contains("setContentBlur(dataUrl, fromChrome, morePending)"),
            "setContentBlur must accept morePending so coalesced retries are not dropped"
        );
    }

    #[test]
    fn chrome_pages_reuse_cached_blur_on_toolbar_hover_and_click() {
        let html = chrome_html();
        assert!(
            html.contains("if (isChromeRenderedPage() && _popupBlurFromChrome) return;"),
            "preCapturePopupBlur must skip redundant full-screen PNG captures on static chrome pages"
        );
        assert!(
            html.contains("if (t && !isChromeRenderedPage()) preCapturePopupBlur(true);"),
            "pointerdown on toolbar buttons must not stall chrome pages with PNG CapturePreview"
        );
        assert!(
            html.contains("if (!isChromeRenderedPage()) {\n    _popupBlurInFlight = true;")
                || html
                    .contains("if (!isChromeRenderedPage()) {\r\n    _popupBlurInFlight = true;"),
            "openSettings must skip CaptureBlurBackdrop on chrome-rendered pages"
        );
        assert!(
            html.contains("function invalidateChromeBlur(")
                && html.contains("_chromeBlurCapturedGen !== _chromeBlurDirtyGen"),
            "chrome blur invalidation must stay sticky across in-flight captures, open popups, and timer resets"
        );
    }

    #[test]
    fn newtab_minimal_and_focus_themes_apply_optical_centering_and_balanced_add_tile() {
        let html = chrome_html();
        assert!(
            html.contains(
                "#newtab-placeholder.nt-theme-minimal .newtab-shell{justify-content:center;align-items:center;gap:0;padding-bottom:clamp(16px,5.5vh,64px)}"
            ),
            "minimal New Tab theme should apply responsive optical vertical lift"
        );
        assert!(
            html.contains(
                "#newtab-placeholder.nt-theme-focus .newtab-shell{justify-content:center;align-items:center;gap:18px;padding-bottom:clamp(16px,5.5vh,64px)}"
            ),
            "focus New Tab theme should apply responsive optical vertical lift and horizontal alignment"
        );
        assert!(
            html.contains(".newtab-shortcut-add{opacity:.85}"),
            "Add shortcut tile should avoid compounded low opacity"
        );
    }
}
