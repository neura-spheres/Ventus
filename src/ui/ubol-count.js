// Lives in one hidden uBOL page: reports how many requests were blocked in a tab when asked.
window.countBlocked = async (tabId, url) => {
  let count = null;
  try {
    // The same address can be open twice; the tab on screen is the one shown last.
    const [tab] = (await chrome.tabs.query({})).filter(tab => tab.url === url)
      .sort((a, b) => b.lastAccessed - a.lastAccessed);
    // While a load waits for its site, the tab still has the old page's count (pendingUrl is set).
    // Empty text means zero. Without the feedback permission it is a placeholder: NaN, sent as null.
    if (tab && !tab.pendingUrl) count = Number(await chrome.action.getBadgeText({tabId: tab.id}));
  } catch {
    // Another window reloaded uBOL, so this page can never read a count again.
    if (!chrome.runtime?.id) return window.ipc.postMessage('{"gone":true}');
  }
  window.ipc.postMessage(JSON.stringify({tab_id: tabId, count}));
};
