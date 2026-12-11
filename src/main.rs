#![cfg_attr(windows, windows_subsystem = "windows")]
#![deny(warnings)]
#![allow(dead_code)]

mod adblock;
mod ai;
mod app;
mod browser;
mod cloud;
mod config;
mod notify;
mod runtime;
mod smtc;
mod storage;
mod ui;
mod updater;
mod utils;
mod version;

fn main() {
    runtime::run();
}

#[cfg(test)]
mod perf_bench {
    use super::*;
    use std::time::Instant;

    #[test]
    #[ignore = "run explicitly with --ignored --nocapture for performance benchmarks"]
    fn benchmark_core_hotpaths() {
        // 1. chrome_html() generation (cold + repeated)
        let t0 = Instant::now();
        let html1 = ui::chrome::chrome_html();
        let chrome_cold = t0.elapsed();
        let t1 = Instant::now();
        for _ in 0..5 {
            std::hint::black_box(ui::chrome::chrome_html());
        }
        let chrome_warm = t1.elapsed() / 5;
        println!(
            "[BENCH] chrome_html: cold={:?}, warm={:?} (len={})",
            chrome_cold,
            chrome_warm,
            html1.len()
        );

        // 2. strictblock::matches() (500 calls on safe & blocked URLs)
        let _ = browser::strictblock::matches("https://example.com/"); // warm OnceLock
        let urls = [
            "https://mail.google.com/mail/u/0/#inbox",
            "https://github.com/neura-spheres/Ventus",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://docs.google.com/document/d/12345/edit",
            "https://news.ycombinator.com/",
        ];
        let t2 = Instant::now();
        for _ in 0..200 {
            for u in &urls {
                std::hint::black_box(browser::strictblock::matches(u));
            }
        }
        let strictblock_1000 = t2.elapsed();
        println!(
            "[BENCH] strictblock::matches x1000: {:?} ({:.3} us/call)",
            strictblock_1000,
            strictblock_1000.as_secs_f64() * 1_000_000.0 / 1000.0
        );

        // 3. adblock::host_matches_list (10,000 calls)
        let exc: Vec<String> = (0..20).map(|i| format!("site{i}.example.com")).collect();
        let t3 = Instant::now();
        for _ in 0..10_000 {
            std::hint::black_box(adblock::host_matches_list("sub.deep.mail.google.com", &exc));
        }
        println!(
            "[BENCH] adblock::host_matches_list x10000: {:?}",
            t3.elapsed()
        );

        // 4. clean_tracking_url (10,000 calls: clean & dirty URLs)
        let t4 = Instant::now();
        for _ in 0..5_000 {
            std::hint::black_box(utils::url::clean_tracking_url(
                "https://github.com/neura-spheres/Ventus/pulls",
            ));
            std::hint::black_box(utils::url::clean_tracking_url(
                "https://example.com/search?q=ventus&page=2&utm_source=test",
            ));
        }
        println!("[BENCH] clean_tracking_url x10000: {:?}", t4.elapsed());

        // 5. Realistic SQLite DB: 5,000 history rows + 200 favicons (with 20 KB base64 blobs) + 100 bookmarks
        let conn = storage::database::in_memory().unwrap();
        storage::migrations::run(&conn).unwrap();
        {
            let tx = conn.unchecked_transaction().unwrap();
            let now = chrono::Utc::now().timestamp_millis();
            for i in 0..5000 {
                let domain_idx = i % 250;
                let url = format!("https://site{domain_idx}.example.com/page/{i}");
                let title = format!("Page {i} on Site {domain_idx}");
                tx.execute(
                    "INSERT INTO history(url, title, workspace_id, visited_at) VALUES(?1,?2,?3,?4)",
                    rusqlite::params![url, title, "default", now - (i as i64) * 60_000],
                )
                .unwrap();
            }
            let fake_icon = format!("data:image/png;base64,{}", "A".repeat(20_000));
            for d in 0..200 {
                let domain = format!("site{d}.example.com");
                tx.execute(
                    "INSERT INTO favicons(domain, favicon_url, data_uri, updated_at) VALUES(?1,?2,?3,?4)",
                    rusqlite::params![domain, format!("https://{domain}/favicon.ico"), fake_icon, now],
                )
                .unwrap();
            }
            for b in 0..100 {
                tx.execute(
                    "INSERT INTO bookmarks(id, url, title, folder_id, position, created_at) VALUES(?1,?2,?3,NULL,?4,?5)",
                    rusqlite::params![
                        format!("bm-{b}"),
                        format!("https://site{b}.example.com/"),
                        format!("Bookmark {b}"),
                        b,
                        now
                    ],
                )
                .unwrap();
            }
            for a in 0..100 {
                tx.execute(
                    "INSERT INTO omnibox_learn(prefix, url, picks, last_pick) VALUES(?1,?2,?3,?4)",
                    rusqlite::params![
                        "si",
                        format!("https://site{a}.example.com/"),
                        (a % 10) + 1,
                        now
                    ],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        let model = browser::omnibox::load(&conn);

        // 5a. omnibox::suggest("si") x10
        let t5 = Instant::now();
        for _ in 0..10 {
            let res = browser::omnibox::suggest(&conn, &model, "si", &[], 8);
            assert!(!res.is_empty());
            std::hint::black_box(res);
        }
        println!(
            "[BENCH] omnibox::suggest('si') avg: {:?}",
            t5.elapsed() / 10
        );

        // 5b. omnibox::suggest("") (recommend) x10
        let t6 = Instant::now();
        for _ in 0..10 {
            let res = browser::omnibox::suggest(&conn, &model, "", &[], 8);
            assert!(!res.is_empty());
            std::hint::black_box(res);
        }
        println!(
            "[BENCH] omnibox::recommend('') avg: {:?}",
            t6.elapsed() / 10
        );

        // 5c. chrome_state_json() x20 with custom 1MB wallpaper + 50 tabs
        let tmp_dir = std::env::temp_dir().join(format!("ventus-bench-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let mut settings = config::AppSettings::default();
        settings.new_tab.wallpaper_data =
            format!("data:image/jpeg;base64,{}", "B".repeat(1_000_000));
        let mut state = app::AppState::new(
            conn,
            settings,
            &tmp_dir,
            "bench-dev".into(),
            "bench-sess".into(),
        );
        for i in 0..50 {
            state
                .tab_manager
                .new_tab(Some(&format!("https://site{i}.example.com/dashboard")));
        }
        let t7 = Instant::now();
        for _ in 0..20 {
            std::hint::black_box(state.chrome_state_json());
        }
        println!(
            "[BENCH] chrome_state_json (50 tabs + 1MB wallpaper) avg: {:?}",
            t7.elapsed() / 20
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
