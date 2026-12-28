//! Writes the same objects twice to a jj-server (docs/s3.md §8, "Client
//! retry"): the retry of a content-addressed write is safe only if a second
//! write of the same object passes and gives the same ID as the first.
//!
//! Per round: a new symlink and a new tree that holds it, and again each
//! head commit of the view (read back from the server), its root tree, the
//! head view and the head operation. Two rounds; round 2 sends the same
//! objects again. Each round ends with a flush of the staged writes. With
//! JJ_SERVER_BATCH_WRITES=0 each write is its own RPC.
//!
//! The check is round 2 == round 1. The column `stored` also shows if the
//! write of an object read back from the server gives its stored ID.
//!
//! Usage: cargo run --manifest-path crates/jj-layer-server/Cargo.toml
//! --example dup-write -- <repo dir, for example <ws>/.jj/repo>

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use futures::executor::block_on;
use jj_lib::backend::{Backend, Tree, TreeValue};
use jj_lib::object_id::ObjectId as _;
use jj_lib::op_heads_store::OpHeadsStore;
use jj_lib::op_store::OpStore;
use jj_lib::repo_path::{RepoPath, RepoPathComponentBuf};
use jj_server_lib::backend::JjServerBackend;
use jj_server_lib::op_heads_store::JjServerOpHeadsStore;
use jj_server_lib::op_store::JjServerOpStore;
use jj_server_lib::util::JjServerConfig;
use jj_server_lib::write_batcher::{is_batch_writes_enabled, shared_write_batcher};

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn main() -> ExitCode {
    let Some(repo) = std::env::args().nth(1).map(PathBuf::from) else {
        eprintln!("usage: dup-write <repo dir>");
        return ExitCode::FAILURE;
    };
    match block_on(run(&repo)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run(repo: &Path) -> Res<bool> {
    let store = repo.join("store");
    let config = JjServerConfig::load_from_store(&store)?;
    let batched = is_batch_writes_enabled();
    let mut backend = JjServerBackend::load(&store)?;
    let mut op_store = JjServerOpStore::load(&repo.join("op_store"))?;
    let op_heads = JjServerOpHeadsStore::load(&repo.join("op_heads"))?;
    if batched {
        let b = shared_write_batcher(
            &config.server_url,
            config.effective_project_id(),
            &config.repo_id,
        );
        backend = backend.with_write_batcher(b.clone());
        op_store = op_store.with_write_batcher(b);
    }

    let op_id = op_heads.get_op_heads().await?.remove(0);
    let op = op_store.read_operation(&op_id).await?;
    let view = op_store.read_view(&op.view_id).await?;
    let mut head_ids: Vec<_> = view
        .head_ids
        .iter()
        .filter(|id| *id != backend.root_commit_id())
        .cloned()
        .collect();
    head_ids.sort();
    let mut commits = Vec::new();
    for id in head_ids {
        commits.push((id.clone(), backend.read_commit(&id).await?));
    }
    let (_, first_commit) = commits.first().ok_or("no head commit but the root")?;
    let tree_id = first_commit.root_tree.first().clone();
    let tree = backend.read_tree(RepoPath::root(), &tree_id).await?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let target = format!("dup-write-{nanos}");

    println!("batched writes: {batched}");
    println!("| object | stored id | round 1 | round 2 | same | stored |");
    println!("|---|---|---|---|---|---|");
    // Per object: name, stored ID (if it existed), the ID of each round.
    let mut rows: Vec<(String, Option<String>, Vec<String>)> = Vec::new();
    let mut new_tree_id = None;
    for round in 0..2 {
        let symlink = backend.write_symlink(RepoPath::root(), &target).await?;
        let new_tree = Tree::from_sorted_entries(vec![(
            RepoPathComponentBuf::new("dup-write")?,
            TreeValue::Symlink(symlink.clone()),
        )]);
        let tid = backend.write_tree(RepoPath::root(), &new_tree).await?;
        let mut ids = vec![
            ("symlink (new)".to_owned(), None, symlink.hex()),
            ("tree (new)".to_owned(), None, tid.hex()),
            (
                "root tree".to_owned(),
                Some(tree_id.hex()),
                backend.write_tree(RepoPath::root(), &tree).await?.hex(),
            ),
        ];
        new_tree_id = Some(tid);
        for (id, commit) in &commits {
            let first_line = commit.description.lines().next().unwrap_or("");
            let written = backend.write_commit(commit.clone(), None).await?.0;
            ids.push((
                format!("commit `{first_line}`"),
                Some(id.hex()),
                written.hex(),
            ));
        }
        ids.push((
            "view".to_owned(),
            Some(op.view_id.hex()),
            op_store.write_view(&view).await?.hex(),
        ));
        ids.push((
            "operation".to_owned(),
            Some(op_id.hex()),
            op_store.write_operation(&op).await?.hex(),
        ));
        jj_server_lib::flush_all_write_batches()?;
        for (i, (name, stored, id)) in ids.into_iter().enumerate() {
            if round == 0 {
                rows.push((name, stored, vec![id]));
            } else {
                rows[i].2.push(id);
            }
        }
    }
    let short = |s: &str| format!("{}…", &s[..12]);
    let mut ok = true;
    for (name, stored, ids) in &rows {
        let same = ids[0] == ids[1];
        ok &= same;
        let stored_col = stored.as_deref().map_or("new".to_owned(), short);
        let round_trip = stored
            .as_ref()
            .map_or("-".to_owned(), |s| (*s == ids[0]).to_string());
        println!(
            "| {name} | {stored_col} | {} | {} | {same} | {round_trip} |",
            short(&ids[0]),
            short(&ids[1])
        );
    }
    // The new tree is on the server: a read from it gives the symlink.
    let new_tree_id = new_tree_id.ok_or("no round")?;
    let back = JjServerBackend::load(&store)?
        .read_tree(RepoPath::root(), &new_tree_id)
        .await?;
    let readable = back.entries().count() == 1;
    println!("new tree readable after the flush: {readable}");
    Ok(ok && readable)
}
