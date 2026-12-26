# SDD ledger — plan: docs/superpowers/plans/2026-12-25-p0-1-human-annotation-eval.md

Repo: C:/Users/Admin/Desktop/lap-dev (branch main, local-only, never pushed)
Plan: docs/superpowers/plans/2026-12-25-p0-1-human-annotation-eval.md  (v2, rewritten after the user chose the slimmed form)
Spec: docs/superpowers/specs/2026-12-25-p0-1-human-annotation-eval-design.md  (v2)
Baseline commit before Task 1: c598e8af

## Tasks
- [x] Task 1: 迁移、聚类快照与确认标记
- [x] Task 2: 复用 A 的批量合并与批次撤销（补上确认标记的撤销）
- [x] Task 3: 前端的确认标记（确认簇）
- [x] Task 4: 新文案的 19 个 locale
- [x] Task 5: 从产品状态派生评测集
- [x] Task 6: 评测指标与人工干预率
- [x] Task 7: 双标注一致率、门禁脚本、基线与手册
- [x] Task 8: 端到端冒烟与全量门禁

## Progress

### 2026-12-26 — all 8 tasks implemented on local `main`
- Task 1 (`6e95bd4f`, later amended): migration 39 (`persons.reviewed_at`, `person_merge_history.source_reviewed_at`, `cluster_snapshots` capped at 5), `Person::{confirm, reviewed_at, store_cluster_snapshot, latest_cluster_snapshot}` + `_with_conn` variants, `reviewed_at` on the `Person` payload (both `get_all` and `get_page`), snapshot write after `cluster_faces` COMMIT, `confirm_person` command registered in `lib.rs`. Tests: confirm, snapshot mapping, 5-snapshot cap, additive migration from 38.
- Task 2 (`6e95bd4f`): `merge_batch_with_conn` / `undo_last_merge_batch_with_conn` carry `source_reviewed_at` through the history row; A's single merge implementation is untouched otherwise. Regression test `undoing_a_merge_restores_the_reviewed_marker`.
- Task 3 + 4 (`7a11e38b`): `api.js::confirmPerson`, `Person.vue` sidebar confirm button + confirmed marker (no drag-and-merge, no second merge primitive), 19 locales with real translations for `confirm_cluster` / `cluster_confirmed`; 2 new component tests (`personSidebar.test.js`), `test:locales` ratchet 0 still green.
- Task 5 + 6 + 7 (`f23d293d`): `src-tauri/src/t_face/eval_set/{mod,export,score,agree}.rs` + `lap eval-set export|score|agree` CLI; `LabelsMeta` provenance (`source`, `dataset_sha256`, `coverage`), `metrics`/`intervention` split, pairwise Cohen's kappa, `.verify/run_p0_gate.ps1`, `scripts/p0_baseline.json` (empty metrics, null intervention rate), `docs/P0_1_ANNOTATION_GUIDE.md`, `.gitignore`. 10 Rust unit tests.
- Task 8: `.verify/p0_smoke_fixture.py` + `.verify/run_p0_smoke.ps1` (`P0-1 smoke passed` on the final release binary); `Lap.exe ep-status` still `decided:false`; `PROJECT_STATUS.md` §9.7 records the outcome.
- Final gates: Rust 626 passed / 0 failed / 14 ignored (`RUST_TEST_THREADS=1`), clippy 0 warnings, unwrap 154 ≤ 166, cast ratchet lowered and locked to 33/36/50, frontend gates OK (typecheck ×3 = 0, `test:all` 573, `test:component` 15 files / 86 tests, `test:locales` 2, build OK), release build OK (Lap.exe 78,908,416 bytes).
- Also fixed a pre-existing Windows shard-creation race in `t_thumb_store::open_shard` (`OPEN_LOCK`) that made `t_thumb_store::tests::concurrent_writes_all_succeed` fail; 3 consecutive runs green.
- Spec/plan inconsistencies resolved in favour of safety + smoke assertions: any unreviewed or unassigned face makes `source="partial"`; a snapshot cluster split across persons counts as `over_merge`; `ClusterSnapshot.assignment` accepts both pair and object JSON forms.
- NOT done (unchanged): real human-annotated evaluation set (≥2,000 faces / ≥100 people, double annotation kappa) and desktop GUI click-through. No accuracy numbers produced; no push, no release.

### 2026-12-26 — follow-up wave: B/C, clustering upgrades, GUI e2e, migration drill (commits f4457af3..939fce13 + audit fix)
- P1-2 `density_microcluster_labels` (HDBSCAN-style mutual reachability, core = 3rd NN) seeds Chinese Whispers; P2-3 `temporal_near_boost` (×1.10 within 120 s, neutral on missing/identical timestamps); P2-2 `face_quality_signals` (yaw/pitch/occlusion proxies from 5-point landmarks) + `MIN_FACE_PX` hard gate (0.5 factor below 12 px).
- B: `PersonSphere.vue` (Fibonacci sphere, drag/wheel/Shift-select, reuses grid event boundary, zero deps); C: `t_scenario.rs` + `get_scenario_clusters` + `ScenarioGrid.vue` + design doc; 19 locales; component tests added (17 files / 90 tests).
- Infra: `LAP_PROFILE_DIR` isolated profile (unit-tested), `LAP_GUI_E2E`-gated WebView2 CDP hook, `t_sqlite/thumb.rs` split (1,265 lines, pure move), production panic constructs 166 → 152 (baseline lowered).
- GUI e2e: native WebView2 renderer cannot boot in this sandbox (multiple env combos, black screen); browser route `.verify/run_gui_browser_e2e.mjs` drives the REAL dist bundle with mocked Tauri internals — 11 assertions green (grid, drill-down/back, confirm marker, multi-select merge dialog incl. target pick, batch undo, sphere, scenario, back).
- Migration drill: `lap migrate-check --db` CLI added (refuses missing file — audit fix, would otherwise create an empty DB and start migrating it); `run_migration_upgrade.ps1`: v34 copy → 39, persons preserved, snapshots present, re-run no-op, rollback byte-identical.
- Final gates: Rust 633 passed / 0 failed / 14 ignored, clippy 0, unwrap 152 ≤ 152, cast 33/36/50, frontend typecheck ×3 = 0, test:all 573, test:component 17/90, test:locales 2, build OK, release OK (78,944,256 bytes), P0-1 smoke passed, ep-status decided:false.
- Still NOT done: real human-annotated evaluation set (no accuracy numbers), native WebView2 e2e (sandbox limitation, documented), real-library P1-1 sampling, push/release 0.0.11.
