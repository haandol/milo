use connectors::source::{FILE_TOO_LARGE_REASON, Port, SNAPSHOT_MAX_BYTES, SNAPSHOT_TOO_LARGE_REASON};
use cruntime::{RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind, RuntimeSnapshotFileMode};
use domain::{Code, SnapshotTooLarge};
use jsjson::obj;
use sha2::{Digest, Sha256};

use crate::aws::NORMAL;
use crate::harness::{Harness, credential, ctx, refusal};

const FILE_LIMIT: usize = 2 * 1024 * 1024;

impl Harness {
    async fn snapshot(&self, sha: &str) -> base::Result<RuntimeSnapshot> {
        self.source.snapshot(&ctx(), &self.connection, &credential(), sha).await
    }
}

fn file<'a>(snapshot: &'a RuntimeSnapshot, path: &str) -> &'a RuntimeSnapshotFile {
    snapshot.files.iter().find(|file| file.path == path).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_snapshot_is_the_whole_commit_without_the_content_of_sensitive_files() {
    let harness = Harness::new();
    let base = harness.base();
    let snapshot = harness.snapshot(&base).await.unwrap();
    let paths: Vec<_> = snapshot.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, [".env", "README.md", "scripts/run.sh", "src/order.ts"]);
    assert_eq!((snapshot.complete, &snapshot.sha), (true, &base));
    assert_eq!(file(&snapshot, ".env").content, None);
    assert_eq!(file(&snapshot, "scripts/run.sh").mode, Some(RuntimeSnapshotFileMode::The100755));
    let order = file(&snapshot, "src/order.ts");
    assert_eq!(order.content.as_deref(), Some("export const total = 1\n"));
    assert_eq!(order.kind, RuntimeSnapshotFileKind::Text);
    assert!(harness.sent("GetFolder").iter().all(|input| input.text("commitSpecifier") == base));

    // A folder that cannot be listed makes no partial tree.
    harness.aws().hook = Some(Box::new(|_, name, input| {
        (name == "GetFolder" && input.text("folderPath") == "/src").then_some(Err("ThrottlingException"))
    }));
    assert_eq!(refusal(harness.snapshot(&base).await), Code::ProviderUnavailable);
    assert_eq!(refusal(harness.snapshot("main").await), Code::InvalidInput);
}

/// U+2028 ends a line for some readers of a name, but not the name.
#[tokio::test(start_paused = true)]
async fn a_line_separator_in_a_name_shows_no_credentials() {
    let harness = Harness::new();
    let base = harness.base();
    let head = harness.aws().commit_on(&base, "a\u{2028}b.key", "NOT_A_SECRET=fixture\n");
    let snapshot = harness.snapshot(&head).await.unwrap();
    assert_eq!(file(&snapshot, "a\u{2028}b.key").content, None);
}

#[tokio::test(start_paused = true)]
async fn throttled_reads_are_sent_again_and_the_snapshot_stays_whole() {
    let harness = Harness::new();
    let mut throttled = 0;
    harness.aws().hook = Some(Box::new(move |_, name, input| {
        let folder = name == "GetFolder" && input.text("folderPath") == "/src";
        let refused = (folder && throttled < 1) || (name == "GetBlob" && throttled < 3);
        throttled += i32::from(refused);
        refused.then_some(Err("ThrottlingException"))
    }));
    let snapshot = harness.snapshot(&harness.base()).await.unwrap();
    assert_eq!((snapshot.files.len(), snapshot.complete), (4, true));
    assert_eq!(file(&snapshot, "src/order.ts").content.as_deref(), Some("export const total = 1\n"));
    // Three folders and three files, and one and two of them again.
    assert_eq!((harness.sent("GetFolder").len(), harness.sent("GetBlob").len()), (4, 5));
}

#[tokio::test]
async fn an_empty_file_is_kept_and_content_an_answer_leaves_out_is_not_taken_for_one() {
    let text = |path: &str, content: &str| (path.to_owned(), content.as_bytes().to_vec(), NORMAL);
    let harness = Harness::with_files([text("empty.txt", ""), text("full.txt", "full\n")]);
    let snapshot = harness.snapshot(&harness.base()).await.unwrap();
    assert_eq!(file(&snapshot, "empty.txt").content.as_deref(), Some(""));
    let full = harness.aws().file("full\n", NORMAL).blob;
    harness.aws().hook = Some(Box::new(move |_, name, input| {
        (name == "GetBlob" && input.text("blobId") == full).then(|| Ok(obj! {}.into()))
    }));
    assert_eq!(refusal(harness.snapshot(&harness.base()).await), Code::ProviderUnavailable);
}

#[tokio::test]
async fn links_and_submodules_keep_no_content() {
    let harness = Harness::new();
    let base = harness.base();
    let sha = base.clone();
    harness.aws().hook = Some(Box::new(move |_, name, _| {
        let folder = obj! {
            "commitId" => &sha,
            "folderPath" => "/",
            "symbolicLinks" => [obj! { "absolutePath" => "/current", "blobId" => "link", "fileMode" => "SYMLINK" }],
            "subModules" => [obj! { "absolutePath" => "vendor/tool", "commitId" => "module" }],
        };
        (name == "GetFolder").then(|| Ok(folder.into()))
    }));
    let snapshot = harness.snapshot(&base).await.unwrap();
    let kinds = snapshot.files.iter().map(|file| (&*file.path, &*file.digest, file.kind, file.content.is_some()));
    let expected = [
        ("current", "link", RuntimeSnapshotFileKind::Symlink, false),
        ("vendor/tool", "module", RuntimeSnapshotFileKind::Submodule, false),
    ];
    assert_eq!(kinds.collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn a_snapshot_past_its_limit_leaves_out_the_largest_binaries_until_it_fits() {
    // Each image is 4 KiB smaller than the one before, and the last one listed is the largest.
    let image = |number: usize| {
        let mut content = [0, number as u8 + 1].repeat(FILE_LIMIT / 2);
        content.truncate(FILE_LIMIT - number * 4096);
        content[..8].copy_from_slice(format!("image {number:02}").as_bytes());
        content
    };
    let mut files = vec![
        ("archive/huge.bin".to_owned(), vec![1; 3 * 1024 * 1024], NORMAL),
        ("src/app.ts".to_owned(), b"export const app = 1\n".to_vec(), NORMAL),
    ];
    files.extend((0..20).rev().map(|number| (format!("img/{:02}.png", 19 - number), image(number), NORMAL)));
    let harness = Harness::with_files(files);
    let snapshot = harness.snapshot(&harness.base()).await.unwrap();
    assert_eq!((snapshot.complete, snapshot.files.len()), (true, 22));
    assert!(jsjson::encode(&snapshot).unwrap().len() <= SNAPSHOT_MAX_BYTES);
    let huge = file(&snapshot, "archive/huge.bin");
    assert_eq!((huge.content.is_some(), huge.reason.as_deref()), (false, Some(FILE_TOO_LARGE_REASON)));
    assert!(file(&snapshot, "src/app.ts").content.is_some());

    let images: Vec<_> = (0..20).map(|number| file(&snapshot, &format!("img/{:02}.png", 19 - number))).collect();
    for (number, listed) in images.iter().enumerate() {
        assert_eq!(
            (listed.kind, listed.mode),
            (RuntimeSnapshotFileKind::Binary, Some(RuntimeSnapshotFileMode::The100644))
        );
        assert_eq!(listed.digest, hex::encode(Sha256::digest(image(number))));
    }
    let left_out = images.iter().take_while(|listed| listed.content.is_none()).count();
    assert!((1..20).contains(&left_out), "{left_out}");
    assert!(images[left_out..].iter().all(|listed| listed.content.is_some()));
    assert!(images[..left_out].iter().all(|listed| listed.reason.as_deref() == Some(SNAPSHOT_TOO_LARGE_REASON)));
}

#[tokio::test]
async fn a_commit_whose_text_alone_is_past_the_limit_makes_no_snapshot() {
    let files = (0..33).map(|number| (format!("data/part-{number:02}.txt"), vec![b'a'; FILE_LIMIT], NORMAL));
    let harness = Harness::with_files(files);
    let error = harness.snapshot(&harness.base()).await.unwrap_err();
    assert!(error.has::<SnapshotTooLarge>());
    assert_eq!(domain::code_of(&error), Code::InvalidInput);
    // The rest of the commit is not read any more.
    assert!(harness.sent("GetBlob").len() < 33);
}
