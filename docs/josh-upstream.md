# Draft upstream issue: josh-proxy refuses every push after 32 packs in the overlay

Status: obsolete, not posted. Upstream fixed the bug in josh-proxy
26.12.4 ([josh-project/josh#2641](https://github.com/josh-project/josh/pull/2641)),
so do not post this draft. We keep it for history. Local evidence and
the fix: `docs/josh.md` §9 and §9.5, `scripts/josh-proxy-repro.nu`.

---

## Title

josh-proxy: pushes fail with "slotmap turned out to be too small" once the
overlay has more than 32 pack files (the push still lands upstream)

## Version

- josh-proxy 26.8.28 (crates.io, built with `cargo install --locked`).
  Lock file: gix 0.86.0, gix-odb 0.83.0.
- git 2.56.1, macOS (arm64). The cause is not platform-specific.
- Options: `josh-proxy --remote http://127.0.0.1:<up> --local <dir>
  --port <p> --no-background`. The result is the same without
  `--no-background`.

## Steps to reproduce

Any smart-HTTP upstream works. We used a minimal `git http-backend` CGI
server on 127.0.0.1 without auth.

1. Make an upstream repo `a.git` with two commits that touch `core/a.txt`.
2. Start one josh-proxy in front of the upstream, with an empty `--local`
   directory.
3. Repeat 17 times, with the same proxy process:

   ```sh
   git clone -q "http://127.0.0.1:<p>/a.git:[::core/].git" c$i
   cd c$i
   echo "step $i" >> core/a.txt
   git commit -qam "step $i"
   git push origin HEAD:main
   cd ..
   ```

4. After each cycle, count the pack indices:
   `ls <local>/overlay/objects/pack/*.idx | wc -l`.

Each cycle adds two packs to the overlay repo. A different filter, or a
new upstream repo per cycle, gives the same result; only the count of
packs matters.

## Expected

All 17 pushes succeed.

## Actual

Pushes 1-16 succeed. The overlay then holds 32 pack indices. Push 17 (and
every later push and new filter through this process) fails:

```
remote: josh-proxy: pre-receive hook
remote: upstream: response status: 500 Internal Server Error
remote: upstream: response body:
remote:
remote: CommitData::read: The slotmap turned out to be too small with 32 entries, would need 1 more
remote: error: hook declined to update refs/heads/main
 ! [remote rejected] HEAD -> main (hook declined)
```

But the push reached the upstream: josh-proxy logs a good push, and
`main` of `a.git` has the commit `step 16`:

```
DEBUG ... josh_proxy::upstream: unapply_filter processed_old=Sha1(...) unapply_result=Sha1(...)
TRACE ... josh_proxy::shell: stdout="" stderr="To http://127.0.0.1:<up>/a.git\n   6c14296..c49effb  refs/request_... -> main"
```

The proxy does not log the 500 error. `git cat-file -t <pushed commit>`
in `<local>/overlay` finds the commit on disk.

The same cause gives a second symptom. When a later push needs a
filtered commit that the proxy wrote after the limit (for example the
first push through a new filter), the log has:

```
WARN ... josh_core::history: range walk: old filtered oid not found
```

and, in our larger test, the push failed before it reached the upstream.

A fresh josh-proxy with an empty `--local` directory does not have the
fault. We did not test a restart on the same `--local` directory. By our
reading of gix, the new process gets max(1.1 x packs on disk, 32) slots,
so the fault would come back after about 10% more packs.

## Cause (our reading of the source)

- `josh_core::cache::transaction::shared_gix_repo` opens each repository
  once per process (`GIX_REPOS`) with `gix::open::Options::isolated()`.
- The gix object store keeps the default slot count,
  `Slots::AsNeededByDiskState { multiplier: 1.1, minimum: 32 }`. It
  computes the count once, from the packs on disk at the first open.
- `josh_memodb` writes a new pack at each drain (before each external
  `git` and at the end of a transaction that writes a ref). Without
  `git repack`, the overlay gains packs with each push.
- When the store refreshes and finds more indices than slots,
  `gix_odb::store::load_index` returns `Error::InsufficientSlots`. Every
  lookup of an object in a new pack then fails.
- In `josh_proxy::upstream::process_repo_update`, the push to the
  upstream (`push_head_url`) comes first. The read of the pushed commit
  for `compute_warnings` comes after it and fails. So the client sees an
  error for a push that has landed.
- In `josh_core::history::unapply_filter`, an error of
  `odb.read_header(old_filtered_oid)` counts as "not found"
  (`range walk: old filtered oid not found`).

## Possible fixes

1. Open the shared repositories with a large fixed slot count (gix
   `Slots::Given(...)`), or reopen the repository (drop the `GIX_REPOS`
   entry) on `InsufficientSlots`.
2. Repack the overlay when its pack count gets near the slot count.
   `--gc` repacks only once per hour.
3. Log the error of `/repo_update` before the 500 response.
4. Do the checks that can fail (read of the pushed commit) before the
   push to the upstream, so that a failed push did not land.

## Workaround

Start a fresh josh-proxy (empty `--local`) before the overlay has more
than 32 pack indices. This is what our test suite does.
