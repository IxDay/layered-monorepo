//! `jj-layer` that can also open a repo on a jj-server (docs/jj-vfs-eval.md
//! §6). Layer workspaces keep the `layer` working copy, so the server gets
//! no workspace record.

use jj_lib::store_factories::StoreFactories;
use jj_server_lib::StoreFactoriesExt as _;
use std::process::ExitCode;

fn main() -> ExitCode {
    finish(jj_layer::runner(jj_server_stores).run().into())
}

fn jj_server_stores() -> StoreFactories {
    let mut stores = StoreFactories::empty();
    stores.add_jj_server();
    stores
}

// jj-server-lib stages small writes in memory; send them before exit, as
// its own CLI does.
fn finish(code: ExitCode) -> ExitCode {
    let flushed = if code == ExitCode::SUCCESS {
        jj_server_lib::flush_all_write_batches()
    } else {
        jj_server_lib::flush_all_staged_operations()
    };
    match flushed {
        Ok(()) => code,
        Err(err) => {
            eprintln!("Error: failed to flush staged jj-server writes: {err}");
            ExitCode::FAILURE
        }
    }
}
