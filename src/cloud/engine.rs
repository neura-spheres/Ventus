//! Keeps this device and the account in step while Ventus runs.
//!
//! The main window holds one open stream (live.rs) and hears each change as it is saved. Edits made
//! here are merged with the last copy heard and saved over exactly that copy, so no upload needs to
//! read first and none can undo another device's. Nothing is sent when the merge changes nothing,
//! which also stops two devices from answering each other for ever.
use super::{ensure_fresh, live, sync, sync::Record, AuthSession};
use crate::storage::{cloud_merge, password_vault};
use anyhow::{bail, Result};
use reqwest::Client;
use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use tokio::time::Instant;

const HOUR: Duration = Duration::from_secs(60 * 60);
const LONGEST_WAIT: Duration = Duration::from_secs(5 * 60);
/// A stream that lasted this long was working, so the next one can start at once.
const HEALTHY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bookmarks,
    History,
    Settings,
    Passwords,
    Tabs,
}

/// One value for each `Kind`, in its order.
pub type Kinds<T> = [T; 5];

impl Kind {
    pub const ALL: Kinds<Kind> = [
        Kind::Bookmarks,
        Kind::History,
        Kind::Settings,
        Kind::Passwords,
        Kind::Tabs,
    ];

    fn name(self) -> &'static str {
        ["bookmarks", "history", "settings", "passwords", "tabs"][self as usize]
    }

    fn merge(self, local: &str, cloud: &str) -> Option<String> {
        match self {
            Kind::Bookmarks => cloud_merge::merge_bookmarks(local, cloud),
            Kind::History => cloud_merge::merge_history(local, cloud),
            Kind::Settings => cloud_merge::merge_settings(local, cloud),
            Kind::Passwords => password_vault::merge(local, cloud),
            Kind::Tabs => cloud_merge::merge_tabs(local, cloud),
        }
    }
}

#[derive(Debug, Clone)]
pub enum News {
    /// The account's copy, saved by another device.
    Changed { kind: Kind, data: String },
    /// Everything in the account has been heard. Said once.
    UpToDate,
    /// The account now has every visit up to this time.
    HistorySaved { until: i64 },
    /// There are more bookmarks than the account can hold, so they stay here. Said once.
    TooManyBookmarks,
}

enum Ask {
    Session(AuthSession),
    Wanted(Kinds<bool>),
    Upload(Kind, String),
}

pub struct Engine {
    pub uid: String,
    pub wanted: Kinds<bool>,
    asks: UnboundedSender<Ask>,
    task: JoinHandle<()>,
}

impl Engine {
    /// With `listen` off it only uploads: other windows leave listening to the main one.
    pub fn start(
        rt: &tokio::runtime::Runtime,
        session: AuthSession,
        wanted: Kinds<bool>,
        listen: bool,
        tell: impl Fn(News) + Send + 'static,
    ) -> Self {
        let (asks, heard) = unbounded_channel();
        let uid = session.uid.clone();
        let web = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default();
        let work = Work {
            session,
            wanted,
            tell,
            web,
            known: Default::default(),
            waiting: Default::default(),
            saves: VecDeque::new(),
            retry: Default::default(),
            told: false,
            too_many: false,
        };
        let task = rt.spawn(work.run(heard, listen));
        Self {
            uid,
            wanted,
            asks,
            task,
        }
    }

    pub fn use_session(&self, session: AuthSession) {
        let _ = self.asks.send(Ask::Session(session));
    }

    pub fn want(&mut self, wanted: Kinds<bool>) {
        self.wanted = wanted;
        let _ = self.asks.send(Ask::Wanted(wanted));
    }

    pub fn upload(&self, kind: Kind, data: String) {
        let _ = self.asks.send(Ask::Upload(kind, data));
    }

    /// Sends what is still waiting, then ends.
    pub fn finish(self) -> JoinHandle<()> {
        self.task
    }
}

/// Waits longer after each failure in a row.
#[derive(Default)]
struct Retry {
    wait: Duration,
    at: Option<Instant>,
}

impl Retry {
    fn failed(&mut self, error: &anyhow::Error) {
        // Not allowed, or the free plan's day is used up: asking again soon cannot help.
        let refused = matches!(error.downcast_ref(), Some(live::Refused(7 | 8)));
        self.wait = if refused {
            LONGEST_WAIT
        } else {
            (self.wait * 2).clamp(Duration::from_secs(1), LONGEST_WAIT)
        };
        self.at = Some(Instant::now() + self.wait);
    }
}

/// Tabs change all day long. The more often this device saved them in the last hour, the longer the
/// next save waits. With no other device to see them, it waits longer still.
fn spacing(saves_last_hour: usize, alone: bool) -> Duration {
    Duration::from_secs(match saves_last_hour {
        _ if alone => 600,
        0..20 => 3,
        20..50 => 60,
        _ => 180,
    })
}

struct Work<T> {
    session: AuthSession,
    wanted: Kinds<bool>,
    tell: T,
    web: Client,
    known: Kinds<Option<Record>>,
    waiting: Kinds<Option<String>>,
    saves: VecDeque<Instant>,
    retry: Kinds<Retry>,
    told: bool,
    too_many: bool,
}

impl<T: Fn(News) + Send + 'static> Work<T> {
    async fn run(mut self, mut asks: UnboundedReceiver<Ask>, listen: bool) {
        let client = live::client();
        let mut stream: Option<live::Stream> = None;
        let mut resume = Vec::new();
        let mut opened = Instant::now();
        let mut reopen = Retry::default();
        if !listen {
            // Another window listens. This one only has to know whether the account has passwords.
            let _ = self.read(Kind::Passwords).await;
        }
        loop {
            let upload_at = Kind::ALL
                .into_iter()
                .filter_map(|kind| self.due(kind))
                .min();
            tokio::select! {
                ask = asks.recv() => match ask {
                    Some(Ask::Session(session)) => self.session = session,
                    Some(Ask::Wanted(wanted)) => {
                        self.wanted = wanted;
                        stream = None;
                        resume.clear();
                        reopen = Retry::default();
                        // What changed here while a kind was off goes up as well.
                        self.told = false;
                    }
                    Some(Ask::Upload(kind, data)) => self.wait(kind, data),
                    None => return self.upload(true).await,
                },
                heard = hear(&mut stream) => match heard {
                    Ok(live::Heard::Record { path, record }) => {
                        let name = path.rsplit('/').next().unwrap_or_default();
                        if let Some(kind) = Kind::ALL.into_iter().find(|kind| kind.name() == name) {
                            self.learn(kind, record);
                        }
                    }
                    Ok(live::Heard::UpToDate) => self.up_to_date(),
                    Err(error) => {
                        tracing::debug!(target: "ventus::sync", %error, "live updates paused");
                        let healthy = opened.elapsed() > HEALTHY;
                        resume = stream.take().filter(|_| healthy).map(|s| s.resume).unwrap_or_default();
                        if healthy {
                            reopen = Retry::default();
                        }
                        reopen.failed(&error);
                        self.look_instead(&reopen).await;
                    }
                },
                _ = until(reopen.at), if listen && stream.is_none() && self.wanted.contains(&true) => {
                    match self.open(&client, &resume).await {
                        Ok(open) => {
                            stream = Some(open);
                            opened = Instant::now();
                        }
                        Err(error) => {
                            tracing::debug!(target: "ventus::sync", %error, "no live updates");
                            resume.clear();
                            reopen.failed(&error);
                            self.look_instead(&reopen).await;
                        }
                    }
                }
                _ = until(upload_at), if upload_at.is_some() => self.upload(false).await,
            }
        }
    }

    async fn freshen(&mut self) -> Result<()> {
        self.session = ensure_fresh(self.session.clone()).await?;
        Ok(())
    }

    async fn open(&mut self, client: &Client, resume: &[u8]) -> Result<live::Stream> {
        self.freshen().await?;
        let paths: Vec<String> = Kind::ALL
            .into_iter()
            .filter(|kind| self.wanted[*kind as usize])
            .map(|kind| sync::record_path(&self.session.uid, kind.name()))
            .collect();
        live::Stream::open(client, &self.session.id_token, &paths, resume).await
    }

    async fn read(&mut self, kind: Kind) -> Result<Record> {
        self.freshen().await?;
        let session = &self.session;
        let record = sync::read(&self.web, &session.id_token, &session.uid, kind.name()).await?;
        self.learn(kind, record.clone());
        Ok(record)
    }

    /// Some networks do not let streams through: look at once the first time, then now and then.
    async fn look_instead(&mut self, reopen: &Retry) {
        if self.told && reopen.wait < LONGEST_WAIT {
            return;
        }
        for kind in Kind::ALL {
            if self.wanted[kind as usize] && self.read(kind).await.is_err() {
                return;
            }
        }
        self.up_to_date();
    }

    fn learn(&mut self, kind: Kind, record: Record) {
        let known = &mut self.known[kind as usize];
        let old = record.version.is_some()
            && known
                .as_ref()
                .is_some_and(|known| known.version >= record.version);
        if old {
            return;
        }
        // That there are no passwords in the account is worth knowing too.
        let none = (kind == Kind::Passwords).then(String::new);
        let data = record.data.clone().or(none);
        if let Some(data) = data.filter(|_| self.wanted[kind as usize]) {
            (self.tell)(News::Changed { kind, data });
        }
        *known = Some(record);
    }

    fn up_to_date(&mut self) {
        if !std::mem::replace(&mut self.told, true) {
            (self.tell)(News::UpToDate);
        }
    }

    fn wait(&mut self, kind: Kind, mut data: String) {
        let old = self.waiting[kind as usize].take();
        // Tabs that go up because of a deletion must do so, even if more tabs changed since.
        if old.is_some_and(|old| old.contains(r#""force":true"#)) {
            data = data.replacen(r#""force":false"#, r#""force":true"#, 1);
        }
        self.waiting[kind as usize] = Some(data);
    }

    fn tabs_at(&self) -> Option<Instant> {
        let local = self.waiting[Kind::Tabs as usize].as_deref()?;
        let last = *self.saves.back()?;
        let known = self.known[Kind::Tabs as usize].as_ref();
        let cloud = known
            .and_then(|known| known.data.as_deref())
            .unwrap_or_default();
        Some(last + spacing(self.saves.len(), cloud_merge::is_alone(local, cloud)))
    }

    /// When this kind may go up. None: nothing is waiting. One that keeps failing never holds back
    /// the others.
    fn due(&self, kind: Kind) -> Option<Instant> {
        self.waiting[kind as usize].as_ref()?;
        let tabs = if kind == Kind::Tabs {
            self.tabs_at()
        } else {
            None
        };
        Some(
            tabs.max(self.retry[kind as usize].at)
                .unwrap_or_else(Instant::now),
        )
    }

    async fn upload(&mut self, closing: bool) {
        while self.saves.front().is_some_and(|at| at.elapsed() > HOUR) {
            self.saves.pop_front();
        }
        for kind in Kind::ALL {
            if !closing && self.due(kind).is_none_or(|at| at > Instant::now()) {
                continue;
            }
            let Some(local) = self.waiting[kind as usize].take() else {
                continue;
            };
            match self.save(kind, &local).await {
                Ok(()) => self.retry[kind as usize] = Retry::default(),
                Err(error) => {
                    tracing::warn!(target: "ventus::sync", %error, kind = kind.name(), "upload failed");
                    self.waiting[kind as usize] = Some(local);
                    self.retry[kind as usize].failed(&error);
                }
            }
        }
    }

    async fn save(&mut self, kind: Kind, local: &str) -> Result<()> {
        for _ in 0..4 {
            let known = match self.known[kind as usize].clone() {
                Some(known) => known,
                None => self.read(kind).await?,
            };
            if let Some(data) = kind.merge(local, known.data.as_deref().unwrap_or_default()) {
                if kind == Kind::Bookmarks {
                    // The account would refuse it every time. The next edit tries again.
                    let too_many = data.len() > cloud_merge::MOST_BOOKMARK_BYTES;
                    if too_many && !std::mem::replace(&mut self.too_many, true) {
                        (self.tell)(News::TooManyBookmarks);
                    }
                    self.too_many = too_many;
                    if too_many {
                        return Ok(());
                    }
                }
                self.freshen().await?;
                let session = &self.session;
                let (token, uid) = (&session.id_token, &session.uid);
                let saved = sync::write(&self.web, token, uid, kind.name(), &data, known.version);
                // None: another device was faster.
                let saved = saved.await?;
                let was_first = saved.is_some();
                self.known[kind as usize] = saved;
                if !was_first {
                    continue;
                }
                if kind == Kind::Tabs {
                    self.saves.push_back(Instant::now());
                }
                if kind == Kind::Passwords {
                    // Whether the account has a vault is worth knowing, even one from here.
                    (self.tell)(News::Changed { kind, data });
                }
            }
            if kind == Kind::History {
                let until = cloud_merge::newest_visit(local);
                (self.tell)(News::HistorySaved { until });
            }
            return Ok(());
        }
        bail!("other devices kept saving first")
    }
}

async fn hear(stream: &mut Option<live::Stream>) -> Result<live::Heard> {
    match stream {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

async fn until(at: Option<Instant>) {
    if let Some(at) = at {
        tokio::time::sleep_until(at).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_busy_day_stays_far_below_the_free_limit() {
        // One device whose tabs change every second for ten hours.
        let (mut saves, mut now, mut total) = (VecDeque::<u64>::new(), 0, 0);
        while now < 36_000 {
            saves.retain(|at| now - at < 3600);
            saves.push_back(now);
            total += 1;
            now += spacing(saves.len(), false).as_secs();
        }
        assert!(total < 700, "{total}");
        assert!(spacing(0, true) > spacing(500, false));
    }

    #[test]
    fn failures_wait_longer_and_longer() {
        let mut retry = Retry::default();
        let waits: Vec<u64> = (0..10)
            .map(|_| {
                retry.failed(&anyhow::anyhow!("offline"));
                retry.wait.as_secs()
            })
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300]);
        let mut retry = Retry::default();
        retry.failed(&live::Refused(8).into());
        assert_eq!(retry.wait, LONGEST_WAIT);
    }

    /// Runs against the Firebase emulators. See docs/SYNC.md.
    #[test]
    #[ignore = "needs the database stand-in"]
    fn two_devices_hear_each_other() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let email = format!("{}@example.com", uuid::Uuid::new_v4());
        let session = rt
            .block_on(super::super::auth::sign_up(&email, "throwaway-1"))
            .unwrap();
        let device = |listen| {
            let (tell, news) = mpsc::channel();
            let engine = Engine::start(&rt, session.clone(), [true; 5], listen, move |news| {
                let _ = tell.send(news);
            });
            (engine, news)
        };
        let changed = |news: &mpsc::Receiver<News>| loop {
            match news
                .recv_timeout(Duration::from_secs(5))
                .expect("nothing heard")
            {
                News::Changed { kind, data } if !data.is_empty() => return (kind, data),
                _ => continue,
            }
        };
        let (a, a_news) = device(true);
        let (b, b_news) = device(true);
        for news in [&a_news, &b_news] {
            while !matches!(
                news.recv_timeout(Duration::from_secs(10)),
                Ok(News::UpToDate)
            ) {}
        }
        let bookmark = |id: &str| {
            format!(
                r#"{{"bookmarks":[{{"id":"{id}","url":"https://{id}.test/","title":"{id}","position":0,"created_at":1,"edited_at":1}}]}}"#
            )
        };
        let start = Instant::now();
        a.upload(Kind::Bookmarks, bookmark("one"));
        let (kind, data) = changed(&b_news);
        println!("heard after {:?}", start.elapsed());
        assert!(kind == Kind::Bookmarks && data.contains("one.test"));

        // Both save at once: neither is lost, and nobody hears their own upload.
        a.upload(Kind::Bookmarks, bookmark("two"));
        b.upload(Kind::Bookmarks, bookmark("three"));
        std::thread::sleep(Duration::from_secs(2));
        let (quiet, quiet_news) = device(true);
        let (_, all) = changed(&quiet_news);
        for id in ["one", "two", "three"] {
            assert!(all.contains(&format!("https://{id}.test/")), "{id} is lost");
        }
        // Saving the same again sends nothing.
        while b_news.try_recv().is_ok() {}
        a.upload(Kind::Bookmarks, all);
        assert!(b_news.recv_timeout(Duration::from_secs(2)).is_err());
        // More bookmarks than the account can hold are said once, and hold back nothing else.
        for _ in 0..2 {
            a.upload(Kind::Bookmarks, bookmark(&"x".repeat(600_000)));
        }
        a.upload(Kind::Settings, r#"{"settings_rev":4}"#.into());
        assert_eq!(changed(&b_news).0, Kind::Settings);
        let said = a_news.try_iter();
        let said = said.filter(|news| matches!(news, News::TooManyBookmarks));
        assert_eq!(said.count(), 1);
        // Closing sends what waits.
        let task = quiet.finish();
        let last = device(false).0;
        last.upload(Kind::Settings, r#"{"settings_rev":5}"#.into());
        rt.block_on(last.finish()).unwrap();
        assert_eq!(changed(&b_news).0, Kind::Settings);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
        });
    }
}
