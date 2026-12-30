use std::sync::atomic::Ordering;

use super::*;
use crate::ports::DriveIndex;
use crate::use_cases::fakes::{
    FakeAuth, FakeDrive, InMemoryBlocks, InMemoryCredentials, InMemorySettings, account,
};
use crate::use_cases::fakes::{InMemoryAccounts, InMemoryIndex, InMemoryStaging};

type Fs<'a> = StreamingDrive<
    'a,
    FakeAuth,
    InMemoryCredentials,
    FakeDrive,
    InMemoryBlocks,
    InMemorySettings,
    InMemoryStaging,
>;

struct World {
    account: Account,
    tokens: TokenProvider<FakeAuth, InMemoryCredentials>,
    drive: FakeDrive,
    cache: InMemoryBlocks,
    settings: InMemorySettings,
    staging: InMemoryStaging,
    state: StreamState,
}

fn world(listing_ttl: Duration) -> World {
    let account = account("1", "ana@x.com");
    World {
        tokens: TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("1", FakeAuth::REFRESH_TOKEN),
        ),
        drive: FakeDrive::new(account.clone())
            .with_folder("root", "docs", "Docs")
            .with_content("docs", "a", "a.txt", "0123456789abcdefghij")
            .with_item(
                "docs",
                "sheet",
                "Budget",
                ItemKind::GoogleDoc {
                    url: "https://docs.google.com/spreadsheets/d/sheet".into(),
                },
            )
            .with_item("docs", "link", "link", ItemKind::Shortcut),
        account,
        cache: InMemoryBlocks::default(),
        settings: InMemorySettings::default(),
        staging: InMemoryStaging::default(),
        // Tiny blocks, so reads span several.
        state: StreamState::new(StreamConfig {
            listing_ttl,
            block_size: 8,
            readahead_blocks: 2,
            // Uploads happen as soon as asked, unless a test says otherwise.
            new_file_quiet: Duration::ZERO,
            retry_backoff: Duration::ZERO,
        }),
    }
}

impl World {
    fn fs(&self) -> Fs<'_> {
        StreamingDrive::new(
            &self.tokens,
            &self.drive,
            &self.cache,
            &self.settings,
            &self.staging,
            &self.state,
            &self.account,
            "conflict".into(),
        )
    }

    async fn path(&self, path: &[&str]) -> Entry {
        let mut dir = ROOT;
        let mut entry = None;
        for name in path {
            let found = self
                .fs()
                .lookup(dir, name)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{name}"));
            dir = found.attr.id;
            entry = Some(found);
        }
        entry.expect("non-empty path")
    }

    /// Lists everything queued for the background, as the mount's task does.
    async fn refresh(&self) {
        while self.fs().refresh_next().await {}
    }
}

fn names(entries: &[Entry]) -> Vec<&str> {
    entries.iter().map(|e| e.name.as_str()).collect()
}

#[tokio::test]
async fn shows_the_drive_without_downloading_anything() {
    let w = world(Duration::from_secs(60));

    assert_eq!(names(&w.fs().list(ROOT).await.unwrap()), ["My Drive"]);
    let docs = w.path(&["My Drive", "Docs"]).await;
    let entries = w.fs().list(docs.attr.id).await.unwrap();

    assert_eq!(names(&entries), ["a.txt", "Budget.html"]);
    assert_eq!(entries[0].attr.size, 20);
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn reads_fetch_only_the_blocks_needed_and_only_once() {
    let w = world(Duration::from_secs(60));
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;

    // Bytes 6..10 span blocks 0 and 1.
    assert_eq!(w.fs().read(a.attr.id, 6, 4).await.unwrap(), b"6789");
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 2);

    assert_eq!(
        w.fs().read(a.attr.id, 0, 100).await.unwrap(),
        b"0123456789abcdefghij"
    );
    // Only the last block was new.
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 3);
    assert_eq!(w.fs().read(a.attr.id, 20, 5).await.unwrap(), b"");
}

#[tokio::test]
async fn sequential_reads_fetch_ahead_in_one_request() {
    let w = world(Duration::from_secs(60));
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;
    let calls = || w.drive.range_calls.load(Ordering::Relaxed);

    // The first read is not known to be sequential: one block.
    assert_eq!(w.fs().read(a.attr.id, 0, 4).await.unwrap(), b"0123");
    assert_eq!(calls(), 1);
    // Continuing where it ended: blocks 1 and 2 come in one request.
    assert_eq!(w.fs().read(a.attr.id, 4, 8).await.unwrap(), b"456789ab");
    assert_eq!(calls(), 2);
    assert_eq!(w.fs().read(a.attr.id, 12, 8).await.unwrap(), b"cdefghij");
    assert_eq!(calls(), 2, "already fetched ahead");
}

#[tokio::test]
async fn new_versions_never_get_stale_blocks() {
    let w = world(Duration::ZERO);
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;
    w.fs().read(a.attr.id, 0, 4).await.unwrap();

    w.drive.set_content("a", "NEW CONTENT");
    w.path(&["My Drive", "Docs", "a.txt"]).await;
    w.refresh().await;
    let again = w.path(&["My Drive", "Docs", "a.txt"]).await;

    assert_eq!(again.attr.id, a.attr.id, "same file keeps its node");
    assert_eq!(again.attr.size, 11);
    assert_eq!(w.fs().read(a.attr.id, 0, 4).await.unwrap(), b"NEW ");
}

#[tokio::test]
async fn google_docs_read_as_their_shortcut() {
    let w = world(Duration::from_secs(60));
    let doc = w.path(&["My Drive", "Docs", "Budget.html"]).await;

    let page = w.fs().read(doc.attr.id, 0, 10_000).await.unwrap();

    assert_eq!(page.len() as u64, doc.attr.size);
    assert!(
        String::from_utf8(page)
            .unwrap()
            .contains("docs.google.com/spreadsheets/d/sheet")
    );
}

#[tokio::test]
async fn renamed_items_keep_their_node() {
    let w = world(Duration::ZERO);
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;

    w.drive.rename("a", "renamed.txt");
    let docs = w.path(&["My Drive", "Docs"]).await;
    w.fs().list(docs.attr.id).await.unwrap();
    w.refresh().await;

    assert!(
        w.fs()
            .lookup(docs.attr.id, "a.txt")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        w.path(&["My Drive", "Docs", "renamed.txt"]).await.attr.id,
        a.attr.id
    );
}

#[tokio::test]
async fn listings_are_reused_until_they_expire() {
    let w = world(Duration::from_secs(60));
    let docs = w.path(&["My Drive", "Docs"]).await;
    w.fs().list(docs.attr.id).await.unwrap();

    w.drive.rename("a", "renamed.txt");

    assert_eq!(names(&w.fs().list(docs.attr.id).await.unwrap())[0], "a.txt");
}

#[tokio::test]
async fn expired_listings_are_shown_at_once_and_refreshed_in_the_background() {
    let w = world(Duration::ZERO);
    let docs = w.docs().await;
    w.fs().list(docs).await.unwrap();
    w.refresh().await;
    w.drive.rename("a", "renamed.txt");
    let calls = w.drive.children_calls.load(Ordering::Relaxed);

    // Shown without asking Drive, and queued.
    assert_eq!(names(&w.fs().list(docs).await.unwrap())[0], "a.txt");
    assert_eq!(w.drive.children_calls.load(Ordering::Relaxed), calls);
    assert!(w.fs().refresh_pending());

    w.refresh().await;
    assert_eq!(names(&w.fs().list(docs).await.unwrap())[0], "renamed.txt");
}

#[tokio::test]
async fn subfolders_are_listed_ahead_of_being_opened() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.fs().mkdir(docs, "Inner").await.unwrap();
    w.fs().list(docs).await.unwrap();

    w.refresh().await;
    let calls = w.drive.children_calls.load(Ordering::Relaxed);

    let inner = w.path(&["My Drive", "Docs", "Inner"]).await;
    assert!(w.fs().list(inner.attr.id).await.unwrap().is_empty());
    assert_eq!(w.drive.children_calls.load(Ordering::Relaxed), calls);
}

#[tokio::test]
async fn a_background_listing_never_undoes_a_change_made_meanwhile() {
    let w = world(Duration::ZERO);
    let docs = w.docs().await;
    w.fs().list(docs).await.unwrap();
    assert!(w.fs().refresh_pending());

    // The queued listing is answered after the folder is created here.
    let fs = w.fs();
    let (_, created) = tokio::join!(fs.refresh_next(), fs.mkdir(docs, "New"));
    created.unwrap();

    assert!(names(&w.fs().list(docs).await.unwrap()).contains(&"New"));
}

#[tokio::test]
async fn failed_background_listings_wait_before_retrying() {
    let w = world(Duration::from_millis(50));
    let docs = w.docs().await;
    w.fs().list(docs).await.unwrap();
    std::thread::sleep(Duration::from_millis(60));
    w.drive.fail_listing("docs");

    w.fs().list(docs).await.unwrap();
    w.refresh().await;
    w.fs().list(docs).await.unwrap();

    assert!(!w.fs().refresh_pending(), "trusted for another listing_ttl");
}

// --- Writing -----------------------------------------------------------------

impl World {
    async fn docs(&self) -> NodeId {
        self.path(&["My Drive", "Docs"]).await.attr.id
    }

    async fn node(&self, name: &str) -> NodeId {
        self.path(&["My Drive", "Docs", name]).await.attr.id
    }

    async fn read_all(&self, node: NodeId) -> String {
        String::from_utf8(self.fs().read(node, 0, 1 << 20).await.unwrap()).unwrap()
    }
}

#[tokio::test]
async fn new_files_are_uploaded_when_closed() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;

    let file = w.fs().create(docs, "new.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"hello").unwrap();
    w.fs().flush(file.attr.id).await.unwrap();
    assert!(
        w.drive.find("docs", "new.txt").is_none(),
        "new files wait for a quiet moment"
    );
    w.fs().upload_pending().await;

    let uploaded = w.drive.find("docs", "new.txt").unwrap();
    assert_eq!(
        w.drive.content(uploaded.id.as_str()).as_deref(),
        Some("hello")
    );
    assert_eq!(w.staging.count(), 0);
    // Reading it back comes from the cache.
    assert_eq!(w.read_all(file.attr.id).await, "hello");
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn edits_become_a_new_version_of_the_same_file() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;

    w.fs().open_write(a, false).await.unwrap();
    w.fs().write(a, 0, b"XYZ").unwrap();
    w.fs().flush(a).await.unwrap();

    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("XYZ3456789abcdefghij")
    );
    assert_eq!(w.read_all(a).await, "XYZ3456789abcdefghij");
}

#[tokio::test]
async fn truncating_replaces_the_content() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;

    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"short").unwrap();
    w.fs().flush(a).await.unwrap();

    assert_eq!(w.drive.content("a").as_deref(), Some("short"));
    assert_eq!(w.fs().attr(a).unwrap().size, 5);
}

#[tokio::test]
async fn changed_in_drive_while_editing_becomes_a_conflict_copy() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"mine").unwrap();
    w.drive.set_content("a", "theirs");

    let outcome = w.fs().flush(a).await.unwrap().unwrap();

    assert_eq!(outcome.conflict_copy.as_deref(), Some("a (conflict).txt"));
    assert_eq!(w.drive.content("a").as_deref(), Some("theirs"));
    let copy = w.drive.find("docs", "a (conflict).txt").unwrap();
    assert_eq!(w.drive.content(copy.id.as_str()).as_deref(), Some("mine"));
}

#[tokio::test]
async fn failed_uploads_are_kept_and_retried_after_a_restart() {
    let mut w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.drive.fail_uploads.store(true, Ordering::Relaxed);
    let file = w.fs().create(docs, "offline.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"safe").unwrap();

    let results = w.fs().upload_pending().await;
    assert!(matches!(results.as_slice(), [(_, Err(_))]), "{results:?}");
    assert_eq!(w.staging.count(), 1);

    // Restart: a new mount finds it, shows it, and uploads it.
    w.state = StreamState::new(w.state.config);
    assert_eq!(w.fs().recover().unwrap(), 1);
    assert_eq!(w.read_all(w.node("offline.txt").await).await, "safe");
    w.drive.fail_uploads.store(false, Ordering::Relaxed);
    let results = w.fs().upload_pending().await;

    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    let uploaded = w.drive.find("docs", "offline.txt").unwrap();
    assert_eq!(
        w.drive.content(uploaded.id.as_str()).as_deref(),
        Some("safe")
    );
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn deleting_moves_to_the_trash() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.fs().unlink(docs, "a.txt").await.unwrap();
    w.fs().unlink(docs, "Budget.html").await.unwrap();

    assert_eq!(w.drive.trashed(), ["a", "sheet"]);
    assert!(w.fs().lookup(docs, "a.txt").await.unwrap().is_none());
}

#[tokio::test]
async fn trash_denial_never_detaches_a_parent() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.drive.set_capabilities(
        "a",
        revolution_drive_domain::Capabilities {
            edit: true,
            trash: false,
            remove_from_my_drive: true,
        },
    );
    assert!(matches!(
        w.fs().unlink(docs, "a.txt").await,
        Err(StreamError::NotPermitted)
    ));
    assert!(w.drive.has("a"));
    assert!(w.drive.trashed().is_empty());

    w.drive.set_capabilities(
        "sheet",
        revolution_drive_domain::Capabilities {
            edit: false,
            trash: false,
            remove_from_my_drive: false,
        },
    );
    assert!(matches!(
        w.fs().unlink(docs, "Budget.html").await,
        Err(StreamError::NotPermitted)
    ));
}

#[tokio::test]
async fn folders_are_created_and_only_empty_ones_removed() {
    let w = world(Duration::from_secs(60));
    let my_drive = w.path(&["My Drive"]).await.attr.id;

    let new = w.fs().mkdir(my_drive, "New").await.unwrap();
    assert!(w.drive.find("root", "New").is_some());
    assert_eq!(w.fs().attr(new.attr.id).unwrap().kind, NodeKind::Dir);

    assert!(matches!(
        w.fs().rmdir(my_drive, "Docs").await,
        Err(StreamError::NotEmpty)
    ));
    w.fs().rmdir(my_drive, "New").await.unwrap();
    assert!(w.drive.find("root", "New").is_none());
}

#[tokio::test]
async fn saving_through_a_temporary_file_keeps_the_files_identity() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    // How gedit and others save: write a temporary file, then rename it over.
    let temp = w.fs().create(docs, ".goutputstream-ABC123").await.unwrap();
    w.fs().write(temp.attr.id, 0, b"saved").unwrap();
    w.fs().flush(temp.attr.id).await.unwrap();
    assert!(
        w.drive.find("docs", ".goutputstream-ABC123").is_none(),
        "temporary files are never uploaded"
    );

    w.fs()
        .rename(docs, ".goutputstream-ABC123", docs, "a.txt")
        .await
        .unwrap();

    assert_eq!(w.drive.content("a").as_deref(), Some("saved"));
    assert!(w.drive.trashed().is_empty());
    assert_eq!(w.read_all(w.node("a.txt").await).await, "saved");
}

#[tokio::test]
async fn renames_and_moves_happen_in_drive() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let my_drive = w.path(&["My Drive"]).await.attr.id;

    w.fs()
        .rename(docs, "a.txt", my_drive, "moved.txt")
        .await
        .unwrap();
    w.fs()
        .rename(docs, "Budget.html", docs, "Budget 2026.html")
        .await
        .unwrap();

    assert_eq!(w.drive.find("root", "moved.txt").unwrap().id.as_str(), "a");
    // A shortcut renames its document, without the extension.
    assert_eq!(
        w.drive.find("docs", "Budget 2026").unwrap().id.as_str(),
        "sheet"
    );
}

#[tokio::test]
async fn google_doc_shortcuts_and_the_account_folder_are_not_writable() {
    let w = world(Duration::from_secs(60));
    let doc = w.node("Budget.html").await;

    assert!(matches!(
        w.fs().open_write(doc, false).await,
        Err(StreamError::NotPermitted)
    ));
    assert!(matches!(
        w.fs().create(ROOT, "x.txt").await,
        Err(StreamError::NotPermitted)
    ));
}

#[tokio::test]
async fn saving_through_an_ordinary_temporary_name_keeps_identity_too() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    // How `sed -i` saves: a temporary file with an ordinary name.
    let temp = w.fs().create(docs, "sedAB12cd").await.unwrap();
    w.fs().write(temp.attr.id, 0, b"edited by sed").unwrap();
    w.fs().flush(temp.attr.id).await.unwrap();

    w.fs()
        .rename(docs, "sedAB12cd", docs, "a.txt")
        .await
        .unwrap();

    assert_eq!(w.drive.content("a").as_deref(), Some("edited by sed"));
    assert!(w.drive.trashed().is_empty());
    assert!(w.drive.find("docs", "sedAB12cd").is_none());
}

#[tokio::test]
async fn new_files_still_changing_are_not_uploaded_yet() {
    let mut w = world(Duration::from_secs(60));
    w.state = StreamState::new(StreamConfig {
        new_file_quiet: Duration::from_secs(60),
        ..w.state.config
    });
    let docs = w.docs().await;
    let file = w.fs().create(docs, "draft.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"draft").unwrap();
    w.fs().flush(file.attr.id).await.unwrap();

    assert!(w.fs().upload_pending().await.is_empty());
    assert!(w.drive.find("docs", "draft.txt").is_none());
    assert_eq!(
        w.read_all(file.attr.id).await,
        "draft",
        "readable meanwhile"
    );
}

#[tokio::test]
async fn edits_of_existing_files_upload_on_close() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"now").unwrap();

    w.fs().flush(a).await.unwrap();

    assert_eq!(w.drive.content("a").as_deref(), Some("now"));
}

#[tokio::test]
async fn deleting_a_file_while_it_uploads_leaves_nothing_in_drive() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let file = w.fs().create(docs, "gone.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"short-lived").unwrap();

    // The upload pauses midway; the file is deleted meanwhile.
    let fs = w.fs();
    let (_, deleted) = tokio::join!(fs.upload_pending(), fs.unlink(docs, "gone.txt"));
    deleted.unwrap();

    assert!(
        w.drive.find("docs", "gone.txt").is_none(),
        "deleted file left in Drive"
    );
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn deleting_a_file_before_its_upload_reads_it_is_not_a_failure() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let file = w.fs().create(docs, "gone.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"short-lived").unwrap();
    w.drive.slow_sessions.store(true, Ordering::Relaxed);

    // Deleted while Drive opens the upload session: the content is gone too.
    let fs = w.fs();
    let (results, deleted) = tokio::join!(fs.upload_pending(), fs.unlink(docs, "gone.txt"));
    deleted.unwrap();

    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    assert!(w.drive.find("docs", "gone.txt").is_none());
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn an_edit_is_uploaded_once_when_closing_and_retrying_overlap() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"saved").unwrap();
    w.drive.slow_sessions.store(true, Ordering::Relaxed);

    // Closing uploads; the periodic check comes while that upload runs.
    let fs = w.fs();
    let (flushed, results) = tokio::join!(fs.flush(a), async {
        tokio::task::yield_now().await;
        fs.upload_pending().await
    });
    flushed.unwrap();

    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 1);
    assert_eq!(w.drive.content("a").as_deref(), Some("saved"));
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn a_new_file_renamed_while_it_uploads_keeps_its_new_name() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    // As file managers do: "New file", then the user types its name.
    let file = w.fs().create(docs, "Untitled").await.unwrap();
    w.fs().write(file.attr.id, 0, b"notes").unwrap();

    let fs = w.fs();
    let (results, renamed) = tokio::join!(
        fs.upload_pending(),
        fs.rename(docs, "Untitled", docs, "notes.txt")
    );
    renamed.unwrap();

    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    assert!(w.drive.find("docs", "Untitled").is_none());
    let uploaded = w.drive.find("docs", "notes.txt").unwrap();
    assert_eq!(
        w.drive.content(uploaded.id.as_str()).as_deref(),
        Some("notes")
    );
    assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 1);
    assert_eq!(w.staging.count(), 0);
    assert_eq!(w.read_all(w.node("notes.txt").await).await, "notes");
}

#[tokio::test]
async fn writes_made_while_a_new_file_uploads_stay_shown_and_follow_it() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let file = w.fs().create(docs, "log.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"one").unwrap();

    let fs = w.fs();
    let (results, written) = tokio::join!(fs.upload_pending(), async {
        fs.write(file.attr.id, 3, b" two")
    });
    written.unwrap();
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");

    // Listed again, Drive has only what the first upload sent.
    w.state.table().invalidate(docs);
    let node = w.node("log.txt").await;
    assert_eq!(w.read_all(node).await, "one two");
    w.fs().upload_pending().await;
    let uploaded = w.drive.find("docs", "log.txt").unwrap();
    assert_eq!(
        w.drive.content(uploaded.id.as_str()).as_deref(),
        Some("one two")
    );
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn saving_over_a_file_while_the_new_content_uploads_updates_that_file() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let temp = w.fs().create(docs, "draft").await.unwrap();
    w.fs().write(temp.attr.id, 0, b"new version").unwrap();

    // Its upload as a new file starts, then it is renamed over a.txt.
    let fs = w.fs();
    let (results, renamed) =
        tokio::join!(fs.upload_pending(), fs.rename(docs, "draft", docs, "a.txt"));
    renamed.unwrap();
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    let results = w.fs().upload_pending().await;
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");

    assert_eq!(w.drive.content("a").as_deref(), Some("new version"));
    assert!(
        w.drive.find("docs", "draft").is_none(),
        "stray copy in Drive"
    );
    assert!(w.drive.find("docs", "a (conflict).txt").is_none());
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn saving_over_a_file_whose_edit_uploads_keeps_the_last_save() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let a = w.node("a.txt").await;
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"first").unwrap();

    // The first save uploads on close, and Drive is slow to answer it; a
    // second one (written aside, then renamed over it, as gedit does) comes
    // meanwhile.
    w.drive.next_upload_lag.store(3, Ordering::Relaxed);
    let fs = w.fs();
    let (flushed, saved) = tokio::join!(fs.flush(a), async {
        let temp = fs.create(docs, "draft").await?;
        fs.write(temp.attr.id, 0, b"second")?;
        fs.rename(docs, "draft", docs, "a.txt").await
    });
    flushed.unwrap();
    saved.unwrap();
    let results = w.fs().upload_pending().await;
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");

    assert_eq!(w.drive.content("a").as_deref(), Some("second"));
    assert!(
        w.drive.find("docs", "a (conflict).txt").is_none(),
        "its own upload taken for someone else's change"
    );
    assert_eq!(w.staging.count(), 0);
}

// --- Desktop trash -------------------------------------------------------------

/// What file managers do to "move to trash" on a mount other than home.
async fn trash_folders(w: &World) -> (NodeId, NodeId) {
    let trash = w.fs().mkdir(ROOT, ".Trash-1000").await.unwrap();
    assert!(trash.attr.private);
    let files = w.fs().mkdir(trash.attr.id, "files").await.unwrap();
    let info = w.fs().mkdir(trash.attr.id, "info").await.unwrap();
    (files.attr.id, info.attr.id)
}

#[tokio::test]
async fn moving_to_the_desktop_trash_moves_to_the_drive_trash() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let (files, info) = trash_folders(&w).await;
    // Written under a temporary name, then renamed (as GIO does).
    let description = w.fs().create(info, "a.txt.trashinfo.TMP123").await.unwrap();
    w.fs()
        .write(description.attr.id, 0, b"[Trash Info]\nPath=...")
        .unwrap();
    w.fs()
        .rename(info, "a.txt.trashinfo.TMP123", info, "a.txt.trashinfo")
        .await
        .unwrap();
    assert!(
        w.fs()
            .lookup(info, "a.txt.trashinfo")
            .await
            .unwrap()
            .is_some()
    );

    w.fs().rename(docs, "a.txt", files, "a.txt").await.unwrap();

    assert_eq!(w.drive.trashed(), ["a"]);
    assert!(w.fs().lookup(docs, "a.txt").await.unwrap().is_none());
    // The file manager's trash view finds it.
    assert!(w.fs().lookup(files, "a.txt").await.unwrap().is_some());
    let root = w.fs().list(ROOT).await.unwrap();
    assert!(root.iter().any(|e| e.name == ".Trash-1000"));
    assert!(
        w.drive.find("docs", "a.txt.trashinfo").is_none(),
        "descriptions stay local"
    );
}

#[tokio::test]
async fn restoring_from_the_desktop_trash_restores_from_the_drive_trash() {
    let w = world(Duration::ZERO);
    let docs = w.docs().await;
    let (files, _) = trash_folders(&w).await;
    let trashed = w.fs().lookup(docs, "a.txt").await.unwrap().unwrap();
    w.fs().rename(docs, "a.txt", files, "a.txt").await.unwrap();

    w.fs().rename(files, "a.txt", docs, "a.txt").await.unwrap();

    assert!(w.drive.has("a"));
    assert!(w.fs().lookup(files, "a.txt").await.unwrap().is_none());
    // The kernel keeps using the node it had: it must still be the file.
    assert_eq!(w.read_all(trashed.attr.id).await, "0123456789abcdefghij");
    assert_eq!(
        w.read_all(w.node("a.txt").await).await,
        "0123456789abcdefghij"
    );
}

#[tokio::test]
async fn failed_trash_lookup_withdraws_write_evidence_but_keeps_read_filters() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let (files, _) = trash_folders(&w).await;
    let node = w.node("Budget.html").await;
    let prior = w.read_all(node).await;
    // Two entries for the same item prevent selecting it after the receipt.
    w.drive.trash_listing.store(2, Ordering::Relaxed);
    assert!(
        w.fs()
            .rename(docs, "Budget.html", files, "Budget.html")
            .await
            .is_err()
    );
    assert_eq!(w.drive.trashed(), ["sheet"]);
    assert_eq!(w.read_all(node).await, prior);
    let before = w.drive.item_calls.load(Ordering::Relaxed);
    assert!(w.fs().unlink(docs, "Budget.html").await.is_err());
    assert_eq!(w.drive.item_calls.load(Ordering::Relaxed), before);
    w.settings.update(|s| {
        s.temporary =
            revolution_drive_domain::local_name::TemporaryFiles::new(false, vec!["Budget".into()])
                .unwrap()
    });
    assert!(w.fs().read(node, 0, 4096).await.is_err());
    w.settings.update(|s| s.temporary = Default::default());
    assert_eq!(w.read_all(node).await, prior);
    assert_eq!(w.drive.trashed(), ["sheet"]);
}

#[tokio::test]
async fn failed_trash_lookup_keeps_the_clean_stage_read_only() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let (files, _) = trash_folders(&w).await;
    let node = w.node("a.txt").await;
    w.fs().open_write(node, false).await.unwrap();
    let prior = w.read_all(node).await;
    w.drive.trash_listing.store(2, Ordering::Relaxed);
    assert!(w.fs().rename(docs, "a.txt", files, "a.txt").await.is_err());
    assert_eq!(w.drive.trashed(), ["a"]);
    assert!(w.fs().write(node, 0, b"bad").is_err());
    assert!(w.fs().open_write(node, true).await.is_err());
    assert!(w.fs().set_len(node, 0).await.is_err());
    assert_eq!(w.read_all(node).await, prior);
    assert_eq!(w.staging.count(), 1);
    assert!(w.staging.list().unwrap().is_empty());
    assert_eq!(w.drive.trashed(), ["a"]);
    assert!(w.fs().flush(node).await.unwrap().is_none());
    let token = w.tokens.access_token(&w.account).await.unwrap();
    w.drive
        .restore(&token, &DriveItemId::new("a"))
        .await
        .unwrap();
    w.state.index_changed(&IndexUpdate {
        rebuilt: true,
        ..Default::default()
    });
    let fresh = w.node("a.txt").await;
    assert_ne!(fresh, node);
    assert!(w.fs().write(node, 0, b"bad").is_err());
    assert_eq!(w.read_all(node).await, prior);
    assert_eq!(w.read_all(fresh).await, prior);
    assert!(w.staging.list().unwrap().is_empty());
}

#[tokio::test]
async fn emptying_the_desktop_trash_never_deletes_from_drive() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let (files, _) = trash_folders(&w).await;
    w.fs().rename(docs, "a.txt", files, "a.txt").await.unwrap();

    w.fs().unlink(files, "a.txt").await.unwrap();

    // Still in the Drive trash, restorable for 30 days.
    let trash = crate::use_cases::DriveTrash::new(&w.tokens, &w.drive, &w.settings);
    let entries = trash.list(&w.account).await.unwrap();
    assert!(entries.iter().any(|e| e.item.id.as_str() == "a"));
}

#[tokio::test]
async fn only_the_trash_can_be_created_in_the_account_folder() {
    let w = world(Duration::from_secs(60));
    assert!(matches!(
        w.fs().mkdir(ROOT, "Notes").await,
        Err(StreamError::NotPermitted)
    ));
    let (_, info) = trash_folders(&w).await;
    assert!(matches!(
        w.fs().mkdir(info, "x").await,
        Err(StreamError::NotPermitted)
    ));
}

#[tokio::test]
async fn trashing_over_a_placeholder_works_as_cosmic_files_does_it() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let (files, info) = trash_folders(&w).await;
    let my_drive = w.path(&["My Drive"]).await.attr.id;
    // trash-rs: description, then an empty placeholder, then the rename over it.
    w.fs().create(info, "a.txt.trashinfo").await.unwrap();
    w.fs().create(files, "a.txt").await.unwrap();
    w.fs().rename(docs, "a.txt", files, "a.txt").await.unwrap();
    // A folder gets an empty folder as placeholder.
    w.fs().mkdir(files, "Docs").await.unwrap();
    w.fs()
        .rename(my_drive, "Docs", files, "Docs")
        .await
        .unwrap();

    assert_eq!(w.drive.trashed(), ["a", "docs"]);
    let names: Vec<_> = w
        .fs()
        .list(files)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["a.txt", "Docs"]);
}

#[tokio::test]
async fn without_drive_the_last_listing_is_still_shown() {
    let w = world(Duration::ZERO);
    let docs = w.docs().await;
    w.fs().list(docs).await.unwrap();

    w.drive.fail_listing("docs");

    let names: Vec<_> = w
        .fs()
        .list(docs)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["a.txt", "Budget.html"]);
}

#[tokio::test]
async fn preloaded_folders_can_be_browsed_without_drive() {
    let w = world(Duration::ZERO);
    w.fs().preload(&DriveItemId::new("docs")).await.unwrap();

    // Nothing was opened by hand, and now Drive cannot be listed.
    w.drive.fail_listing("root");
    w.drive.fail_listing("docs");

    let file = w.path(&["My Drive", "Docs", "a.txt"]).await;
    assert_eq!(file.attr.size, 20);
}

#[tokio::test]
async fn preloading_a_file_lists_the_folder_holding_it() {
    let w = world(Duration::ZERO);
    w.fs().preload(&DriveItemId::new("a")).await.unwrap();
    w.drive.fail_listing("root");
    w.drive.fail_listing("docs");

    assert_eq!(w.path(&["My Drive", "Docs", "a.txt"]).await.attr.size, 20);
}

// --- Index -------------------------------------------------------------------

type IndexedFs<'a> = StreamingDrive<
    'a,
    FakeAuth,
    InMemoryCredentials,
    IndexedDrive<FakeDrive, InMemoryIndex>,
    InMemoryBlocks,
    InMemorySettings,
    InMemoryStaging,
>;

/// A mount whose listings come from the index once it is built.
struct IndexWorld {
    account: Account,
    tokens: TokenProvider<FakeAuth, InMemoryCredentials>,
    drive: IndexedDrive<FakeDrive, InMemoryIndex>,
    cache: InMemoryBlocks,
    settings: InMemorySettings,
    staging: InMemoryStaging,
    state: StreamState,
}

impl IndexWorld {
    fn new() -> Self {
        Self::with(|drive| drive)
    }

    /// With more in Drive than `world` has.
    fn with(more: impl FnOnce(FakeDrive) -> FakeDrive) -> Self {
        let World {
            account,
            tokens,
            drive,
            cache,
            settings,
            staging,
            state,
        } = world(Duration::from_secs(60));
        settings.update(|s| s.set_mode(&account.id, revolution_drive_domain::SyncMode::Stream));
        let drive = IndexedDrive::new(
            more(drive),
            InMemoryIndex::default(),
            account.id.clone(),
            InMemoryAccounts::with([account.clone()]),
        );
        Self {
            account,
            tokens,
            drive,
            cache,
            settings,
            staging,
            state,
        }
    }

    fn fs(&self) -> IndexedFs<'_> {
        StreamingDrive::new(
            &self.tokens,
            &self.drive,
            &self.cache,
            &self.settings,
            &self.staging,
            &self.state,
            &self.account,
            "conflict".into(),
        )
    }

    fn fake(&self) -> &FakeDrive {
        self.drive.inner().0
    }

    fn index(&self) -> &InMemoryIndex {
        self.drive.inner().1
    }

    fn children_calls(&self) -> usize {
        self.fake().children_calls.load(Ordering::Relaxed)
    }

    /// Runs an index update as the mount's task does.
    async fn update(&self) -> Result<IndexUpdate, AppError> {
        let update = UpdateIndex::new(
            &self.tokens,
            self.fake(),
            self.index(),
            &InMemoryAccounts::with([self.account.clone()]),
        )
        .execute(&self.account)
        .await?;
        self.state.index_changed(&update);
        Ok(update)
    }

    async fn names(&self, path: &[&str]) -> Vec<String> {
        let mut dir = ROOT;
        for name in path {
            dir = self
                .fs()
                .lookup(dir, name)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{name}"))
                .attr
                .id;
        }
        let entries = self.fs().list(dir).await.unwrap();
        entries.into_iter().map(|e| e.name).collect()
    }
}

#[tokio::test]
async fn once_indexed_the_drive_is_browsed_without_asking_drive() {
    let w = IndexWorld::new();
    assert!(w.update().await.unwrap().rebuilt);

    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["a.txt", "Budget.html"]
    );
    assert_eq!(w.children_calls(), 0);
}

#[tokio::test]
async fn before_the_index_is_built_folders_are_listed_from_drive() {
    let w = IndexWorld::new();

    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["a.txt", "Budget.html"]
    );
    assert!(w.children_calls() > 0);
}

#[tokio::test]
async fn changes_in_drive_show_as_soon_as_the_feed_reports_them() {
    let w = IndexWorld::new();
    w.update().await.unwrap();
    w.names(&["My Drive", "Docs"]).await;

    w.fake().rename("a", "renamed.txt");
    let update = w.update().await.unwrap();

    assert!(!update.rebuilt);
    assert_eq!(update.folders, [DriveItemId::new("docs")]);
    // Listed again at once, though the listing had not expired.
    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["renamed.txt", "Budget.html"]
    );
    assert_eq!(w.children_calls(), 0);
}

#[tokio::test]
async fn local_changes_are_in_the_index_before_the_feed_reports_them() {
    let w = IndexWorld::new();
    w.update().await.unwrap();
    let docs = w
        .fs()
        .lookup(ROOT, "My Drive")
        .await
        .unwrap()
        .unwrap()
        .attr
        .id;
    let docs = w.fs().lookup(docs, "Docs").await.unwrap().unwrap().attr.id;

    w.fs().mkdir(docs, "New").await.unwrap();
    w.fs().unlink(docs, "a.txt").await.unwrap();
    let file = w.fs().create(docs, "b.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"b").unwrap();
    w.fs().flush(file.attr.id).await.unwrap();
    w.fs().upload_pending().await;

    let mut names = w.names(&["My Drive", "Docs"]).await;
    names.sort();
    assert_eq!(names, ["Budget.html", "New", "b.txt"]);
    assert_eq!(w.children_calls(), 0);
}

#[tokio::test]
async fn the_indexed_drive_can_be_browsed_without_drive() {
    let w = IndexWorld::new();
    w.update().await.unwrap();

    w.fake().fail_listing("root");
    w.fake().fail_listing("docs");
    // After a restart offline, not even an access token can be had.
    w.tokens.credentials().delete(&w.account.id).await.unwrap();
    w.tokens.forget(&w.account);

    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["a.txt", "Budget.html"]
    );
}

#[tokio::test]
async fn the_whole_drive_is_listed_again_now_and_then() {
    let w = IndexWorld::new();
    w.update().await.unwrap();
    assert!(!w.update().await.unwrap().rebuilt);

    let old = SystemTime::now() - REBUILD_INTERVAL;
    w.index().set_built(&w.account.id, old);

    assert!(w.update().await.unwrap().rebuilt);
}

#[tokio::test]
async fn a_failed_first_listing_leaves_no_index() {
    let w = IndexWorld::new();
    w.fake().fail_listing("root");

    assert!(w.update().await.is_err());
    assert_eq!(w.index().status(&w.account.id).unwrap(), None);
}

#[tokio::test]
async fn trashed_folders_come_back_with_their_content() {
    let w = IndexWorld::new();
    w.update().await.unwrap();
    let token = w.tokens.access_token(&w.account).await.unwrap();
    assert_eq!(w.children_calls(), 0);
    w.drive
        .trash(&token, &DriveItemId::new("docs"))
        .await
        .unwrap();
    // Exactly two fresh safety listings before Trash. Browsing and restoration
    // must use the existing index without making additional folder requests.
    let before_restore = w.children_calls();
    assert_eq!(before_restore, 2);
    w.state.table().invalidate_all();
    assert!(!w.names(&["My Drive"]).await.contains(&"Docs".to_string()));

    w.drive
        .restore(&token, &DriveItemId::new("docs"))
        .await
        .unwrap();
    w.state.table().invalidate_all();

    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["a.txt", "Budget.html"]
    );
    assert_eq!(w.children_calls() - before_restore, 0);
}

#[tokio::test]
async fn new_shared_drives_show_as_soon_as_the_feed_reports_them() {
    let w = IndexWorld::new();
    w.update().await.unwrap();
    assert_eq!(w.names(&[]).await, ["My Drive"]);

    w.fake().add_shared_drive("team", "Team");
    assert!(w.update().await.unwrap().drives_changed);

    assert_eq!(w.names(&[]).await, ["My Drive", "Shared drives"]);
    assert!(
        w.names(&["Shared drives"])
            .await
            .contains(&"Team".to_string())
    );
}

// --- Same-name siblings --------------------------------------------------------

/// `world`, plus a file named like `a.txt` in another folder, with an id
/// that sorts before it: moved next to it, it would be numbered first.
fn same_names() -> World {
    let mut w = world(Duration::ZERO);
    let drive = std::mem::replace(&mut w.drive, FakeDrive::new(w.account.clone()));
    w.drive = drive
        .with_folder("root", "other", "Other")
        .with_content("other", "0a", "a.txt", "theirs")
        .with_folder("other", "0docs", "Docs");
    w
}

impl World {
    /// Lists `dir` again, as after its listing expired.
    async fn relist(&self, dir: NodeId) {
        self.fs().list(dir).await.unwrap();
        self.refresh().await;
    }
}

#[tokio::test]
async fn a_same_name_file_joining_never_takes_the_path_of_a_shown_one() {
    let w = same_names();
    let docs = w.docs().await;
    let mine = w.node("a.txt").await;

    w.drive.move_to("0a", "docs");
    w.relist(docs).await;

    assert_eq!(w.node("a.txt").await, mine);
    assert_eq!(w.read_all(w.node("a (2).txt").await).await, "theirs");
    // Programs that save by path still write into the file they opened:
    // by opening the path again...
    let again = w.node("a.txt").await;
    w.fs().open_write(again, true).await.unwrap();
    w.fs().write(again, 0, b"reopened").unwrap();
    w.fs().flush(again).await.unwrap();
    assert_eq!(w.drive.content("a").as_deref(), Some("reopened"));
    // ...or through a temporary file renamed over it.
    let temp = w.fs().create(docs, ".goutputstream-X").await.unwrap();
    w.fs().write(temp.attr.id, 0, b"renamed over").unwrap();
    w.fs().flush(temp.attr.id).await.unwrap();
    w.fs()
        .rename(docs, ".goutputstream-X", docs, "a.txt")
        .await
        .unwrap();
    assert_eq!(w.drive.content("a").as_deref(), Some("renamed over"));
    assert_eq!(w.drive.content("0a").as_deref(), Some("theirs"));
}

#[tokio::test]
async fn same_name_files_keep_their_names_when_one_leaves() {
    let w = same_names();
    let docs = w.docs().await;
    let mine = w.node("a.txt").await;
    w.drive.move_to("0a", "docs");
    w.relist(docs).await;
    let theirs = w.node("a (2).txt").await;
    assert_ne!(theirs, mine);

    w.drive.remove("a");
    w.relist(docs).await;

    assert_eq!(
        names(&w.fs().list(docs).await.unwrap()),
        ["a (2).txt", "Budget.html"]
    );
    assert_eq!(w.node("a (2).txt").await, theirs);
}

#[tokio::test]
async fn a_same_name_folder_joining_never_takes_the_path_of_a_shown_one() {
    let w = same_names();
    let my_drive = w.path(&["My Drive"]).await.attr.id;
    let docs = w.docs().await;

    w.drive.move_to("0docs", "root");
    w.relist(my_drive).await;

    assert_eq!(w.docs().await, docs);
    assert_eq!(
        w.path(&["My Drive", "Docs (2)"]).await.attr.kind,
        NodeKind::Dir
    );
}

#[tokio::test]
async fn a_same_name_shared_drive_never_takes_the_path_of_a_shown_one() {
    let w = same_names();
    w.drive.add_shared_drive("team", "Team");
    let shared = w.path(&["Shared drives"]).await.attr.id;
    let team = w.path(&["Shared drives", "Team"]).await.attr.id;

    w.drive.add_shared_drive("0team", "Team");
    w.relist(shared).await;

    assert_eq!(w.path(&["Shared drives", "Team"]).await.attr.id, team);
    assert_ne!(w.path(&["Shared drives", "Team (2)"]).await.attr.id, team);
}

impl IndexWorld {
    /// What the file at `My Drive/Docs/<name>` reads.
    async fn content(&self, name: &str) -> String {
        let fs = self.fs();
        let my_drive = fs.lookup(ROOT, "My Drive").await.unwrap().unwrap().attr.id;
        let docs = fs.lookup(my_drive, "Docs").await.unwrap().unwrap().attr.id;
        let file = fs.lookup(docs, name).await.unwrap().unwrap().attr.id;
        String::from_utf8(fs.read(file, 0, 100).await.unwrap()).unwrap()
    }

    /// The id of the item `Offline` makes available offline for `path`.
    async fn offline_add(&self, path: &str) -> String {
        crate::use_cases::Offline::new(
            &self.tokens,
            self.fake(),
            &self.cache,
            &self.settings,
            self.index(),
            8,
        )
        .add(&self.account, std::path::Path::new(path))
        .await
        .unwrap()
        .id
        .to_string()
    }
}

#[tokio::test]
async fn kept_names_stay_after_a_restart_and_offline_uses_them_too() {
    let mut w = IndexWorld::with(|drive| {
        drive
            .with_folder("root", "other", "Other")
            .with_content("other", "0a", "a.txt", "theirs")
    });
    w.update().await.unwrap();
    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["a.txt", "Budget.html"]
    );
    let restart = |w: &mut IndexWorld| w.state = world(Duration::from_secs(60)).state;
    let (content, offline) = (IndexWorld::content, IndexWorld::offline_add);
    restart(&mut w);

    w.fake().move_to("0a", "docs");
    w.update().await.unwrap();
    assert_eq!(content(&w, "a.txt").await, "0123456789abcdefghij");
    assert_eq!(content(&w, "a (2).txt").await, "theirs");
    restart(&mut w);
    assert_eq!(content(&w, "a.txt").await, "0123456789abcdefghij");
    assert_eq!(content(&w, "a (2).txt").await, "theirs");
    assert_eq!(offline(&w, "My Drive/Docs/a.txt").await, "a");
    assert_eq!(offline(&w, "My Drive/Docs/a (2).txt").await, "0a");

    w.fake().remove("a");
    w.update().await.unwrap();
    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["a (2).txt", "Budget.html"]
    );
    restart(&mut w);
    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["a (2).txt", "Budget.html"]
    );
    assert_eq!(offline(&w, "My Drive/Docs/a (2).txt").await, "0a");
}

#[tokio::test]
async fn names_kept_by_background_listings_are_recorded_too() {
    let mut w = IndexWorld::with(|drive| {
        drive
            .with_folder("root", "other", "Other")
            .with_content("other", "0a", "a.txt", "theirs")
    });
    w.state = world(Duration::ZERO).state;
    w.update().await.unwrap();
    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["a.txt", "Budget.html"]
    );

    // Changes reach the index, and the expired listing is refreshed.
    w.fake().move_to("0a", "docs");
    UpdateIndex::new(
        &w.tokens,
        w.fake(),
        w.index(),
        &InMemoryAccounts::with([w.account.clone()]),
    )
    .execute(&w.account)
    .await
    .unwrap();
    w.names(&["My Drive", "Docs"]).await;
    while w.fs().refresh_next().await {}

    let recorded = w
        .index()
        .local_names(&w.account.id, &DriveItemId::new("docs"))
        .unwrap();
    assert_eq!(
        recorded,
        HashMap::from([
            (DriveItemId::new("0a"), "a (2).txt".to_owned()),
            (DriveItemId::new("a"), "a.txt".into()),
            (DriveItemId::new("sheet"), "Budget.html".into())
        ])
    );
}

#[tokio::test]
async fn interrupted_or_unchanged_prefill_never_replays_as_an_edit() {
    for interrupt in [true, false] {
        let mut w = world(Duration::from_secs(60));
        let a = w.node("a.txt").await;
        let original = "0123456789abcdefghij";
        if interrupt {
            w.drive.set_content("a", "short");
            assert!(w.fs().open_write(a, false).await.is_err());
            w.drive.set_content("a", original);
        } else {
            w.fs().open_write(a, false).await.unwrap();
            w.fs().write(a, 0, b"").unwrap();
        }
        w.state = StreamState::new(w.state.config);
        assert_eq!(w.fs().recover().unwrap(), 0);
        assert!(w.fs().upload_pending().await.is_empty());
        assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 0);
        assert_eq!(w.drive.content("a").as_deref(), Some(original));
    }
}

#[tokio::test]
async fn editing_a_prefill_survives_restart() {
    let mut w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().open_write(a, false).await.unwrap();
    w.fs().write(a, 0, b"XYZ").unwrap();
    w.state = StreamState::new(w.state.config);
    assert_eq!(w.fs().recover().unwrap(), 1);
    let results = w.fs().upload_pending().await;
    assert!(matches!(results.as_slice(), [(_, Ok(_))]));
    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("XYZ3456789abcdefghij")
    );
}

#[tokio::test]
async fn late_index_rebuild_or_delta_cannot_restore_a_disconnected_index() {
    use crate::ports::{AccountRepository, CredentialStore, RefreshToken};
    use crate::use_cases::RemoveAccount;
    use crate::use_cases::fakes::InMemorySyncState;
    for delta in [false, true] {
        for relink in [false, true] {
            let mut w = world(Duration::ZERO);
            let b = account("2", "b@example.invalid");
            let repo = InMemoryAccounts::with([w.account.clone(), b.clone()]);
            let index = InMemoryIndex::default();
            index
                .rebuild(&b.id, &[], &[], "other", SystemTime::now())
                .unwrap();
            let other = index.status(&b.id).unwrap();
            if delta {
                UpdateIndex::new(&w.tokens, &w.drive, &index, &repo)
                    .execute(&w.account)
                    .await
                    .unwrap();
            }
            let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
            w.drive.metadata_barrier = Some(barrier.clone());
            let update = UpdateIndex::new(&w.tokens, &w.drive, &index, &repo);
            let disconnect = async {
                barrier.wait().await;
                RemoveAccount::new(
                    &w.tokens,
                    &repo,
                    &w.settings,
                    &index,
                    &InMemorySyncState::default(),
                )
                .disconnect(&w.account)
                .await
                .unwrap();
                if relink {
                    repo.save(&w.account).unwrap();
                    w.tokens
                        .credentials()
                        .store(&w.account.id, &RefreshToken::new(FakeAuth::REFRESH_TOKEN))
                        .await
                        .unwrap();
                }
                barrier.wait().await;
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(update.execute(&w.account), disconnect)
            })
            .await
            .unwrap();
            assert!(result.is_err());
            assert!(index.status(&w.account.id).unwrap().is_none());
            assert_eq!(index.status(&b.id).unwrap(), other);
            assert!(w.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn cached_delete_refuses_moved_and_edited_drive_items() {
    for moved in [true, false] {
        let w = world(Duration::from_secs(60));
        let docs = w.docs().await;
        w.fs().lookup(docs, "a.txt").await.unwrap().unwrap();
        if moved {
            w.drive.move_to("a", "root")
        } else {
            w.drive.set_content("a", "newer")
        }
        assert!(matches!(
            w.fs().unlink(docs, "a.txt").await,
            Err(StreamError::NotPermitted)
        ));
        assert!(w.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn stale_source_cannot_replace_another_file() {
    for moved in [true, false] {
        let w = world(Duration::from_secs(60));
        let docs = w.docs().await;
        w.fs().list(docs).await.unwrap();
        if moved {
            w.drive.move_to("a", "root")
        } else {
            w.drive.set_content("a", "changed")
        }
        assert!(matches!(
            w.fs().rename(docs, "a.txt", docs, "Budget.html").await,
            Err(StreamError::NotPermitted)
        ));
        assert!(w.drive.requests().is_empty());
        assert!(w.drive.trashed().is_empty());
    }
}

#[tokio::test]
async fn rmdir_checks_hidden_and_new_children_beyond_the_index() {
    for hidden in [true, false] {
        let w = IndexWorld::with(|drive| {
            let drive = drive.with_folder("root", "empty", "Empty");
            if hidden {
                drive.with_item("empty", "hidden", "hidden", ItemKind::Shortcut)
            } else {
                drive
            }
        });
        w.update().await.unwrap();
        let root = w
            .fs()
            .lookup(ROOT, "My Drive")
            .await
            .unwrap()
            .unwrap()
            .attr
            .id;
        let folder = w.fs().lookup(root, "Empty").await.unwrap().unwrap().attr.id;
        assert!(w.fs().list(folder).await.unwrap().is_empty());
        if !hidden {
            w.fake().move_to("a", "empty")
        }
        assert!(matches!(
            w.fs().rmdir(root, "Empty").await,
            Err(StreamError::NotEmpty)
        ));
        assert!(w.children_calls() > 0);
        assert!(w.fake().requests().is_empty());
    }
}

#[tokio::test]
async fn detached_stage_rejects_writes_and_resize() {
    let w = world(Duration::from_secs(60));
    let node = w.node("a.txt").await;
    w.fs().open_write(node, false).await.unwrap();
    let Some(Content::Staged(key)) = w.state.table().content(node) else {
        panic!("stage missing")
    };
    w.state.table().staged.remove(&key);
    assert!(w.fs().write(node, 0, b"new").is_err());
    assert!(w.fs().set_len(node, 2).await.is_err());
    assert_eq!(
        w.staging.read_at(&key, 0, 20).unwrap(),
        b"0123456789abcdefghij"
    );
}

#[tokio::test]
async fn failed_prefix_or_resize_cannot_upload_or_replay() {
    for resize in [false, true] {
        let mut w = world(Duration::from_secs(60));
        let node = w.node("a.txt").await;
        w.fs().open_write(node, false).await.unwrap();
        if resize {
            w.fs().write(node, 0, b"previous").unwrap();
        }
        let Some(Content::Staged(key)) = w.state.table().content(node) else {
            panic!("stage missing")
        };
        w.staging.fail_next_edit();
        if resize {
            assert!(w.fs().set_len(node, 3).await.is_err());
            assert_eq!(w.staging.read_at(&key, 0, 20).unwrap(), b"pre");
        } else {
            assert!(w.fs().write(node, 0, b"abcdef").is_err());
            assert_eq!(
                w.staging.read_at(&key, 0, 20).unwrap(),
                b"ab23456789abcdefghij"
            );
        }
        assert!(w.fs().flush(node).await.is_err());
        assert!(w.fs().upload_pending().await.is_empty());
        assert!(w.fs().drop_staged(&key).is_err());
        w.state = StreamState::new(w.state.config);
        assert!(w.fs().recover().is_err());
        assert!(w.fs().upload_pending().await.is_empty());
        assert_eq!(w.staging.count(), 1);
        assert!(w.drive.requests().is_empty());
        assert_eq!(
            w.drive.content("a").as_deref(),
            Some("0123456789abcdefghij")
        );
    }
}

#[tokio::test]
async fn replacement_keeps_the_original_destination_across_a_listing_refresh() {
    let w = same_names();
    let docs = w.docs().await;
    w.fs().list(docs).await.unwrap();
    w.drive.yield_item.store(true, Ordering::Relaxed);
    let fs = w.fs();
    let (result, ()) = tokio::join!(biased;fs.rename(docs,"Budget.html",docs,"a.txt"),async{
        w.drive.move_to("a","other");
        w.drive.move_to("0a","docs");
        w.state.table().invalidate(docs);
        fs.list(docs).await.unwrap();
    });
    assert!(result.is_err());
    assert!(w.drive.requests().is_empty());
    assert!(w.drive.trashed().is_empty());
    assert_eq!(w.drive.content("0a").as_deref(), Some("theirs"));
}

#[tokio::test]
async fn temporary_save_cannot_update_a_moved_target_before_or_after_restart() {
    for offline in [false, true] {
        let mut w = world(Duration::from_secs(60));
        let docs = w.docs().await;
        let name = ".goutputstream-ABC123";
        let temp = w.fs().create(docs, name).await.unwrap();
        w.fs().write(temp.attr.id, 0, b"saved").unwrap();
        w.fs().list(docs).await.unwrap();
        if offline {
            w.drive.fail_uploads.store(true, Ordering::Relaxed);
            w.fs().rename(docs, name, docs, "a.txt").await.unwrap();
            w.drive.fail_uploads.store(false, Ordering::Relaxed);
            w.state = StreamState::new(w.state.config);
            assert_eq!(w.fs().recover().unwrap(), 1);
        }
        w.drive.move_to("a", "root");
        let before = w.drive.requests();
        if offline {
            assert!(matches!(
                w.fs().upload_pending().await.as_slice(),
                [(_, Err(_))]
            ));
        } else {
            assert!(w.fs().rename(docs, name, docs, "a.txt").await.is_err());
        }
        assert_eq!(w.drive.requests(), before);
        assert_eq!(w.staging.count(), 1);
        assert_eq!(
            w.drive.content("a").as_deref(),
            Some("0123456789abcdefghij")
        );
    }
}

#[tokio::test]
async fn a_pending_create_and_a_same_name_remote_block_ambiguous_unlink() {
    let mut w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let file = w.fs().create(docs, "ambiguous").await.unwrap();
    w.fs().write(file.attr.id, 0, b"pending").unwrap();
    w.drive.lose_response.store(true, Ordering::Relaxed);
    assert!(matches!(
        w.fs().upload_pending().await.as_slice(),
        [(_, Err(_))]
    ));
    let before = w.drive.requests();
    w.state = StreamState::new(w.state.config);
    assert_eq!(w.fs().recover().unwrap(), 1);
    let docs = w.docs().await;
    assert!(matches!(
        w.fs().unlink(docs, "ambiguous").await,
        Err(StreamError::NotPermitted)
    ));
    assert_eq!(w.drive.requests(), before);
    assert!(w.drive.trashed().is_empty());
    assert_eq!(w.staging.count(), 1);
}

#[tokio::test]
async fn replacement_cannot_move_a_folder_into_its_descendant() {
    let mut w = world(Duration::from_secs(60));
    w.drive = w
        .drive
        .with_folder("docs", "child", "Child")
        .with_folder("child", "target", "Empty");
    let root = w.path(&["My Drive"]).await.attr.id;
    let child = w.path(&["My Drive", "Docs", "Child"]).await.attr.id;
    let log = w.drive.mutation_log();
    assert!(w.fs().rename(root, "Docs", child, "Empty").await.is_err());
    assert!(log().is_empty());
    assert!(w.drive.has("target"));
    assert!(w.drive.trashed().is_empty());
}

#[tokio::test]
async fn missing_revisions_hold_stream_trash_and_staged_bytes_after_restart() {
    for empty in [true, false] {
        let mut w = world(Duration::from_secs(60));
        w.drive.undigested("a", "first", false, empty);
        let docs = w.docs().await;
        let node = w.node("a.txt").await;
        w.drive.undigested("a", "other", false, empty);
        assert!(w.fs().unlink(docs, "a.txt").await.is_err());
        let (files, _) = trash_folders(&w).await;
        let root = w.path(&["My Drive"]).await.attr.id;
        assert!(w.fs().rename(root, "Docs", files, "Docs").await.is_err());
        w.fs().open_write(node, true).await.unwrap();
        w.fs().write(node, 0, b"pending").unwrap();
        let Some(Content::Staged(key)) = w.state.table().content(node) else {
            panic!("stage missing")
        };
        assert!(w.fs().flush(node).await.is_err());
        w.state = StreamState::new(w.state.config);
        assert_eq!(w.fs().recover().unwrap(), 1);
        assert!(matches!(
            w.fs().upload_pending().await.as_slice(),
            [(_, Err(_))]
        ));
        assert_eq!(w.staging.read_at(&key, 0, 7).unwrap(), b"pending");
        assert_eq!(w.drive.raw("a"), b"other");
        assert!(w.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn digestless_size_change_blocks_trash_with_the_same_time() {
    let w = world(Duration::from_secs(60));
    w.drive.undigested("a", "first", true, false);
    let docs = w.docs().await;
    w.node("a.txt").await;
    w.drive.undigested("a", "longer", true, false);
    assert!(w.fs().unlink(docs, "a.txt").await.is_err());
    assert!(w.drive.requests().is_empty());
    assert_eq!(w.drive.raw("a"), b"longer");
}

#[tokio::test]
async fn rmdir_rejects_a_child_arriving_after_the_empty_listing() {
    let w = IndexWorld::with(|drive| {
        drive.with_folder("root", "deep", "Empty").with_content(
            "docs",
            "leaf",
            "child",
            "preserved",
        )
    });
    w.update().await.unwrap();
    let root = w
        .fs()
        .lookup(ROOT, "My Drive")
        .await
        .unwrap()
        .unwrap()
        .attr
        .id;
    let folder = w.fs().lookup(root, "Empty").await.unwrap().unwrap().attr.id;
    assert!(w.fs().list(folder).await.unwrap().is_empty());
    w.fake().subtree_race.store(4, Ordering::Relaxed);
    assert!(w.fs().rmdir(root, "Empty").await.is_err());
    assert!(w.fake().find("deep", "child").is_some());
    assert!(w.fake().has("deep"));
    assert!(w.fake().requests().is_empty());
}

#[tokio::test]
async fn legacy_digestless_pin_survives_cleanup_but_never_seeds_an_edit() {
    let mut w = IndexWorld::new();
    w.fake().undigested("a", "first", true, false);
    w.update().await.unwrap();
    assert_eq!(w.offline_add("My Drive/Docs/a.txt").await, "a");
    let key = BlockKey {
        account: w.account.id.clone(),
        file: DriveItemId::new("a"),
        version: "t60000000000".into(),
        index: 0,
    };
    w.cache.put(&key, b"first").unwrap();
    w.state = StreamState::new(w.state.config);
    assert_eq!(w.content("a.txt").await, "first");
    assert_eq!(w.fake().range_calls.load(Ordering::Relaxed), 0);
    let offline =
        crate::use_cases::Offline::new(&w.tokens, w.fake(), &w.cache, &w.settings, w.index(), 8);
    assert_eq!(
        offline
            .clear_cache(std::slice::from_ref(&w.account))
            .await
            .unwrap(),
        0
    );
    assert!(w.cache.contains(&key));
    w.fake().undigested("a", "other", true, false);
    let fs = w.fs();
    let mut node = ROOT;
    for name in ["My Drive", "Docs", "a.txt"] {
        node = fs.lookup(node, name).await.unwrap().unwrap().attr.id;
    }
    fs.open_write(node, false).await.unwrap();
    assert_eq!(fs.read(node, 0, 5).await.unwrap(), b"other");
    assert_eq!(w.fake().range_calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn pin_before_mount_reserves_the_plain_name_across_a_rebuild() {
    let w = IndexWorld::with(|d| {
        d.with_folder("root", "other", "Other")
            .with_content("other", "0a", "a.txt", "theirs")
    });
    assert_eq!(w.offline_add("My Drive/Docs/a.txt").await, "a");
    w.fake().move_to("0a", "docs");
    w.update().await.unwrap();
    assert_eq!(w.content("a.txt").await, "0123456789abcdefghij");
    assert_eq!(w.content("a (2).txt").await, "theirs");

    let mut w = IndexWorld::with(|d| {
        d.with_folder("root", "other", "Other")
            .with_content("other", "z", "report", "mine")
            .with_content("other", "b", "report", "later")
    });
    w.update().await.unwrap();
    w.fake().move_to("z", "docs");
    assert_eq!(w.offline_add("My Drive/Docs/report").await, "z");
    w.fake().fail_listing("docs");
    assert!(
        !w.names(&["My Drive", "Docs"])
            .await
            .contains(&"report".to_owned())
    );
    w.fake().resume_listing("docs");
    w.fake().move_to("b", "docs");
    w.update().await.unwrap();
    w.state = StreamState::new(w.state.config);
    assert_eq!(w.content("report").await, "mine");
    assert_eq!(w.content("report (2)").await, "later");
    assert_eq!(w.offline_add("My Drive/Docs/report").await, "z");
    w.fake().move_to("z", "other");
    w.update().await.unwrap();
    w.state = StreamState::new(w.state.config);
    assert!(
        !w.names(&["My Drive", "Docs"])
            .await
            .contains(&"report".to_owned())
    );
    assert!(
        !w.index()
            .local_names(&w.account.id, &DriveItemId::new("docs"))
            .unwrap()
            .contains_key(&DriveItemId::new("z"))
    );
}

#[tokio::test]
async fn refreshed_versions_cannot_adopt_an_old_prefill_or_a_competing_truncation() {
    let w = IndexWorld::new();
    w.update().await.unwrap();
    assert_eq!(w.content("a.txt").await, "0123456789abcdefghij");
    let fs = w.fs();
    let mut node = ROOT;
    for name in ["My Drive", "Docs", "a.txt"] {
        node = fs.lookup(node, name).await.unwrap().unwrap().attr.id;
    }
    let changed = "abcdefghijklmnopqrst";
    w.fake().yield_item.store(true, Ordering::Relaxed);
    let (result, ()) = tokio::join!(biased;fs.open_write(node,false),async{
        w.fake().set_content("a",changed);
        w.update().await.unwrap();
        w.names(&["My Drive","Docs"]).await;
    });
    assert!(result.is_err());
    assert_eq!(w.fake().raw("a"), changed.as_bytes());
    assert!(fs.upload_pending().await.is_empty());
    assert_eq!(w.content("a.txt").await, changed);
    let Some(Content::File { id, version, .. }) = w.state.table().content(node) else {
        panic!("expected file")
    };
    let key = BlockKey {
        account: w.account.id.clone(),
        file: id,
        version,
        index: 0,
    };
    w.cache.put(&key, b"badbytes").unwrap();
    assert!(fs.open_write(node, false).await.is_err());
    w.fake().yield_item.store(true, Ordering::Relaxed);
    let (loser, winner) = tokio::join!(biased;fs.open_write(node,true),async{
        fs.open_write(node,true).await.unwrap();
        fs.write(node,0,b"winner").unwrap();
        fs.read(node,0,6).await.unwrap()
    });
    assert!(loser.is_err());
    assert_eq!(winner, b"winner");
    assert_eq!(fs.read(node, 0, 6).await.unwrap(), b"winner");
    assert_eq!(w.fake().raw("a"), changed.as_bytes());
    assert!(w.fake().requests().is_empty());
}

#[tokio::test]
async fn stale_mount_cannot_displace_a_newer_pin_with_its_previous_owner() {
    for offline in [false, true] {
        let w = IndexWorld::with(|d| {
            d.with_folder("root", "other", "Other")
                .with_content("docs", "b", "report", "old")
                .with_content("other", "z", "report", "pinned")
        });
        w.update().await.unwrap();
        assert_eq!(w.content("report").await, "old");
        w.fake().move_to("b", "other");
        w.fake().move_to("z", "docs");
        assert_eq!(w.offline_add("My Drive/Docs/report").await, "z");
        w.fake().move_to("b", "docs");
        if offline {
            w.fake().fail_listing("docs");
            w.state.table().listings.clear();
            assert!(
                !w.names(&["My Drive", "Docs"])
                    .await
                    .contains(&"report".to_owned())
            );
            w.fake().resume_listing("docs");
        }
        w.update().await.unwrap();
        assert_eq!(w.content("report").await, "pinned");
        assert_eq!(w.content("report (2)").await, "old");
        assert_eq!(w.offline_add("My Drive/Docs/report").await, "z");
    }
}

#[tokio::test]
async fn desktop_trash_retains_nested_stages_even_after_restart() {
    for create in [true, false] {
        let mut w = world(Duration::from_secs(60));
        w.drive = w
            .drive
            .with_folder("docs", "deep", "Deep")
            .with_content("deep", "child", "inner", "remote");
        let deep = w.path(&["My Drive", "Docs", "Deep"]).await.attr.id;
        let node = if create {
            w.fs().create(deep, "new").await.unwrap().attr.id
        } else {
            let id = w.path(&["My Drive", "Docs", "Deep", "inner"]).await.attr.id;
            w.fs().open_write(id, true).await.unwrap();
            id
        };
        w.fs().write(node, 0, b"pending").unwrap();
        w.state = StreamState::new(w.state.config);
        assert_eq!(w.fs().recover().unwrap(), 1);
        let root = w.path(&["My Drive"]).await.attr.id;
        let (files, _) = trash_folders(&w).await;
        assert!(w.fs().rename(root, "Docs", files, "Docs").await.is_err());
        assert!(w.drive.requests().is_empty());
        assert!(w.drive.has("child"));
        let stage = w.staging.list().unwrap().pop().unwrap();
        assert_eq!(w.staging.read_at(&stage.key, 0, 7).unwrap(), b"pending");
    }
}

#[tokio::test]
async fn temporarily_hidden_owner_keeps_its_plain_name_after_restart_and_pinning() {
    let mut w = IndexWorld::with(|d| {
        d.with_folder("root", "other", "Other")
            .with_content("other", "0a", "a.txt", "later")
    });
    assert_eq!(w.offline_add("My Drive/Docs/a.txt").await, "a");
    w.fake().hide_content("a");
    w.fake().move_to("0a", "docs");
    w.update().await.unwrap();
    for _ in 0..2 {
        w.state = StreamState::new(w.state.config);
        let names = w.names(&["My Drive", "Docs"]).await;
        assert!(!names.contains(&"a.txt".to_owned()));
        assert_eq!(w.content("a (2).txt").await, "later");
        let offline = crate::use_cases::Offline::new(
            &w.tokens,
            w.fake(),
            &w.cache,
            &w.settings,
            w.index(),
            8,
        );
        assert!(
            offline
                .add(&w.account, std::path::Path::new("My Drive/Docs/a.txt"))
                .await
                .is_err()
        );
        assert_eq!(w.offline_add("My Drive/Docs/a (2).txt").await, "0a");
    }
    w.fake().set_content("a", "restored");
    w.update().await.unwrap();
    w.state = StreamState::new(w.state.config);
    assert_eq!(w.content("a.txt").await, "restored");
    assert_eq!(w.content("a (2).txt").await, "later");
}

#[tokio::test]
async fn file_trash_and_open_cannot_retire_a_new_edit_or_publish_a_late_truncation() {
    for desktop in [false, true] {
        let w = world(Duration::from_secs(60));
        let docs = w.docs().await;
        let node = w.node("a.txt").await;
        let (files, _) = trash_folders(&w).await;
        let fs = w.fs();
        fs.open_write(node, false).await.unwrap();
        w.drive.yield_item.store(true, Ordering::Relaxed);
        let (result, ()) = tokio::join!(biased; async{
            if desktop{fs.rename(docs,"a.txt",files,"a.txt").await}else{fs.unlink(docs,"a.txt").await}
        },async{fs.write(node,0,b"edit").unwrap();});
        assert!(result.is_err());
        assert_eq!(fs.read(node, 0, 4).await.unwrap(), b"edit");
        assert!(w.drive.requests().is_empty());
    }
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let node = w.node("a.txt").await;
    let fs = w.fs();
    w.drive.yield_item.store(true, Ordering::Relaxed);
    let (open, trash) = tokio::join!(biased;fs.open_write(node,true),fs.unlink(docs,"a.txt"));
    trash.unwrap();
    assert!(open.is_err());
    assert!(w.staging.list().unwrap().is_empty());
}

#[tokio::test]
async fn t05_working_copy_receipt_racing_a_save_never_trashes_either_id() {
    let w = world(Duration::from_secs(60));
    w.settings.update(|s| s.temporary.enabled = true);
    let docs = w.docs().await;
    let temp = w.fs().create(docs, "draft.tmp").await.unwrap();
    w.fs().write(temp.attr.id, 0, b"new version").unwrap();

    // Its upload as a new file starts, then it is renamed over a.txt.
    let fs = w.fs();
    let (results, renamed) = tokio::join!(
        fs.upload_pending(),
        fs.rename(docs, "draft.tmp", docs, "a.txt")
    );
    renamed.unwrap();
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    let working = w.drive.find("docs", "draft.tmp").unwrap();
    assert_eq!(
        w.drive.content(working.id.as_str()).as_deref(),
        Some("new version")
    );
    assert_eq!(w.staging.count(), 1);
    let results = w.fs().upload_pending().await;
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");

    assert_eq!(w.drive.content("a").as_deref(), Some("new version"));

    assert!(fs.upload_pending().await.is_empty());
    assert_eq!(w.staging.count(), 0);
    assert_eq!(w.drive.find("docs", "draft.tmp").unwrap().id, working.id);
    assert!(w.drive.trashed().is_empty());
    assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 2);
    assert_eq!(
        w.drive
            .requests()
            .iter()
            .map(|(_, op, id)| (*op, id.as_str()))
            .collect::<Vec<_>>(),
        [("create", "docs"), ("update", "a")]
    );
}
