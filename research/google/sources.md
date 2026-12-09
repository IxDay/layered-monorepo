# Sources: Google version control and surrounding system

Read on 2026-12-04. "PDF" means a copy was saved (`papers/`, kept outside the repo, for copyright).

## Primary (Google authors)

- [S1] Potvin & Levenberg, "Why Google Stores Billions of Lines of Code in a Single Repository", CACM 59(7), July 2016. DOI https://doi.org/10.1145/2854146 . Full text read from the archived CACM page: https://web.archive.org/web/2023id_/https://cacm.acm.org/magazines/2016/7/204032-why-google-stores-billions-of-lines-of-code-in-a-single-repository/fulltext . Main source for Piper, CitC, trunk, OWNERS, Rosie, scale (Jan 2015). No PDF: ACM DL and CACM return 403 to scripts.
- [S2] Google Research page for S1: https://research.google/pubs/pub45424/ . Citation only.
- [S3] Rachel Potvin, @Scale 2015 talk "The Motivation for a Monolithic Codebase", video: https://www.youtube.com/watch?v=W71BTkUbdqE (title confirmed, content not watched).
- [S4] Third-party notes on the @Scale 2015 talk (Nov 2015): https://gist.github.com/MartinAmps/c290bc01454d3c1b8c39 . Slide numbers, CitC snapshots on every write.
- [S5] Winters, Manshreck, Wright (eds.), "Software Engineering at Google" (O'Reilly 2020), free at https://abseil.io/resources/swe-book . Chapter 16 Version Control and Branch Management: https://abseil.io/resources/swe-book/html/ch16.html
- [S6] Same book, chapter 17 Code Search: https://abseil.io/resources/swe-book/html/ch17.html
- [S7] Same book, chapter 18 Build Systems and Build Philosophy (Blaze/Bazel, Forge, ObjFS): https://abseil.io/resources/swe-book/html/ch18.html
- [S8] Same book, chapter 19 Critique: https://abseil.io/resources/swe-book/html/ch19.html
- [S9] Same book, chapter 22 Large-Scale Changes (Rosie, TAP train): https://abseil.io/resources/swe-book/html/ch22.html
- [S10] Same book, chapter 23 Continuous Integration (TAP): https://abseil.io/resources/swe-book/html/ch23.html
- [S11] Jaspan et al., "Advantages and Disadvantages of a Monolithic Repository: A Case Study at Google", ICSE-SEIP 2018. PDF from Google Research: https://storage.googleapis.com/gweb-research2023-media/pubtools/4479.pdf (page: https://research.google/pubs/advantages-and-disadvantages-of-a-monolithic-codebase/). PDF `papers/jaspan-2018-monorepo-adv-disadv-seip.pdf`.
- [S12] Sadowski et al., "Lessons from Building Static Analysis Tools at Google", CACM 61(4), 2018. PDF from Google Research: https://storage.googleapis.com/gweb-research2023-media/pubtools/4365.pdf . PDF `papers/sadowski-2018-static-analysis-lessons-cacm.pdf`. Path-based ownership, hermetic Bazel, Tricorder numbers.
- [S13] Sadowski et al., "Modern Code Review: A Case Study at Google", ICSE-SEIP 2018. PDF: https://storage.googleapis.com/gweb-research2023-media/pubtools/4476.pdf . PDF `papers/sadowski-2018-modern-code-review-seip.pdf`. Critique stats over 9M changes.
- [S14] Fergus Henderson, "Software Engineering at Google", arXiv:1702.01715 (2017, rev. 2019). https://arxiv.org/abs/1702.01715 . PDF `papers/henderson-2017-swe-at-google-arxiv.pdf`. OWNERS inheritance, hermetic Blaze, BUILD files.
- [S15] Corbett et al., "Spanner: Google's Globally-Distributed Database", OSDI 2012. https://www.usenix.org/system/files/conference/osdi12/osdi12-final-16.pdf . PDF `papers/corbett-2012-spanner-osdi.pdf`. Only for the storage layer under Piper; it does not name Piper.
- [S16] Google Open Source glossary (Piper, CitC, Fig, CL, google3, Copybara, Rosie, Git-on-Borg): https://opensource.google/documentation/reference/glossary
- [S17] Google Open Source, //third_party policy: https://opensource.google/documentation/reference/thirdparty
- [S18] Copybara README: https://github.com/google/copybara
- [S19] Copybara reference doc (core.workflow origin_files, destination_files, mode, reversible_check; core.move): https://raw.githubusercontent.com/google/copybara/master/docs/reference.md
- [S20] MOE (Make Open Easy), predecessor of Copybara, archived: https://github.com/google/moe
- [S21] Bazel concepts, packages and workspaces: https://bazel.build/concepts/build-ref
- [S22] Bazel visibility: https://bazel.build/concepts/visibility

## Mercurial / Fig

- [S23] Mercurial 4.4 sprint notes (2017), section "State of hg at Google": https://wiki.mercurial-scm.org/4.4sprint/Notes . 2.5% of commits via hg, narrowhg, srcfs/citc VFS, `hg citc`, `hg uploadchain`, auto narrowspec.
- [S24] Google Open Source Blog, Mercurial sprint 2017: https://opensource.googleblog.com/2017/03/dispatches-from-latest-mercurial-sprints.html
- [S25] Google Open Source Blog, Mercurial sprint Munich 2014 (shallow/narrow clone plan): https://opensource.googleblog.com/2014/10/mercurial-makers-meet-in-munich.html
- [S26] Martin von Zweigbergk, "Mercurial at Google, also known as Fig" (slides, 2023-04-06): https://mercurial.paris/download/Mercurial%20at%20Google.pdf . NOT READ: TLS certificate of the host does not match. Content known only from a search snippet (UNVERIFIED).

## Perforce

- [S27] Perforce Helix Core command reference, views (client view mapping, `-`, `+`, `&`, order): https://help.perforce.com/helix-core/server-apps/cmdref/current/Content/CmdRef/views.html
- [S28] Perforce `p4 client` reference: https://perforce.com/manuals/cmdref/Content/CmdRef/p4_client.html (seen in search only).

## Secondary

- [S29] Wikipedia, Piper (source control system): https://en.wikipedia.org/wiki/Piper_(source_control_system) . Says under 1% of files are access-controlled (2016).
- [S30] Engadget, Sep 2015, on the @Scale talk: https://www.engadget.com/2015/09/18/googles-codebase-is-ludicrously-huge-for-good-reason/ (seen in search only).
- [S31] LWN on jj and a planned Google cloud backend: https://lwn.net/Articles/958468 (seen in search only; jj is out of scope here).
