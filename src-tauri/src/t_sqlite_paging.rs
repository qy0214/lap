//! Paging helpers for the file list queries, split out of `t_sqlite`.
//!
//! They are pure string transformations over the SQL the list builders assemble,
//! so they can be read, reviewed and tested without loading the whole catalog
//! module (audit item M6).

/// The four joins every list query starts with. Kept as a single-line string
/// so [`Self::defer_page_join`] can rebuild the outer (page) query from it.
pub const BASE_FROM: &str = "FROM afiles a LEFT JOIN afolders b ON a.folder_id = b.id \
    LEFT JOIN albums c ON b.album_id = c.id \
    LEFT JOIN afiles lpv ON a.live_photo_video_id = lpv.id \
    LEFT JOIN afolders lpf ON lpv.folder_id = lpf.id";

/// The folder-visibility derived join added by round2 Task 2: one row per
/// folder with the album-exists / excluded-folder / search-exclusion verdicts
/// and the owning album's media columns.
///
/// The trailing `LIMIT -1` is load-bearing: without it SQLite flattens the
/// derived table into the outer query and every `vf.*` reference turns back
/// into a per-row correlated subquery. With it the plan is a single
/// `CO-ROUTINE vf` (one pass over `afolders` per statement) joined by
/// `folder_id`, which is what makes bulk queries independent of library size.
pub fn visibility_folder_subquery() -> String {
    let album_exists = "EXISTS (SELECT 1 FROM afolders scope_folder
                JOIN albums scope_album ON scope_album.id = scope_folder.album_id
                WHERE scope_folder.id = b.id)";
    let folder_allowed = format!(
        "(b.id NOT IN (
                SELECT excluded_folder.id FROM afolders excluded_folder
                JOIN albums excluded_album ON excluded_album.id = excluded_folder.album_id
                WHERE excluded_album.excluded_folders != '[]'
                  AND {}
            ))",
        crate::t_sqlite::AFile::album_folder_excluded_predicate(
            "excluded_folder",
            "excluded_album"
        )
    );
    format!(
        "(SELECT b.id AS folder_id, b.path,
                ({album_exists}) AS album_exists,
                {folder_allowed} AS folder_allowed,
                sa.file_types AS file_types,
                sa.small_image_filter AS small_image_filter,
                {search_ok} AS search_ok
         FROM afolders b
         LEFT JOIN albums sa ON sa.id = b.album_id
         LIMIT -1)",
        search_ok = crate::t_sqlite::AFile::search_exclusion_condition("b"),
    )
}

/// `JOIN <visibility subset> vf ON a.folder_id = vf.folder_id`. Kept in this
/// module so [`defer_page_join`] can rebuild outer queries whose predicates
/// reference `vf` columns from the same SQL text the builders use.
pub fn visibility_folder_join() -> String {
    format!(
        "JOIN {} vf ON a.folder_id = vf.folder_id",
        visibility_folder_subquery()
    )
}

/// True when the predicate list references any table other than `afiles`, so
/// the id-only page query still needs the joins.
pub fn predicates_need_joins(predicates: &str) -> bool {
    let lowered = predicates.to_ascii_lowercase();
    [
        " b.", " c.", " cf.", " t.", " lpv.", " lpf.", " p.", " tg.", " ta.", " f.",
        " vf.", " vc.",
    ]
    .iter()
    .any(|alias| lowered.contains(alias))
}

/// Rewrite `<select> FROM ... ORDER BY <o> LIMIT ? OFFSET ?` into a deferred
/// join, so the rows that get *skipped* never materialise.
///
/// With a plain `OFFSET`, SQLite fetches every skipped row (58 columns, four
/// joins) before it can reach the page: measured on a 406k-row catalog,
/// `OFFSET 300000` cost 3256 ms. The inner `SELECT a.id` is join-free whenever
/// the predicates only touch `afiles`, which turns the skip into a covering
/// index walk (~12 ms); only the rows of the page are then fetched in full.
/// Parameter order is preserved: the outer query carries no placeholders, so
/// filter params, limit, then offset still bind in the same sequence.
pub fn defer_page_join(sql: &str) -> Option<String> {
    const TAIL: &str = " LIMIT ? OFFSET ?";
    const MARK: &str = " FROM afiles a ";
    let tail_at = sql.rfind(TAIL)?;
    let head = &sql[..tail_at];
    let order_at = head.rfind(" ORDER BY ")?;
    let mark_at = head.find(MARK)?;
    if mark_at > order_at {
        return None;
    }
    let select_part = &head[..mark_at];
    if !select_part.trim_start().to_ascii_uppercase().starts_with("SELECT") {
        return None;
    }
    // "FROM afiles a ... [WHERE ...] [GROUP BY ...]" — reused verbatim so the
    // filters (and their parameters) stay in their original order.
    let inner_from = &head[mark_at + 1..];
    let order = &head[order_at..];

    let (predicates, group) = match inner_from.find(" WHERE ") {
        Some(pos) => {
            let rest = &inner_from[pos..];
            match rest.find(" GROUP BY ") {
                Some(g) => (&rest[..g], &rest[g..]),
                None => (rest, ""),
            }
        }
        None => match inner_from.find(" GROUP BY ") {
            Some(g) => ("", &inner_from[g..]),
            None => ("", ""),
        },
    };
    let joins_free = !predicates_need_joins(predicates);
    let inner_select = if joins_free {
        format!("SELECT a.id FROM afiles a{predicates}{group}{order}{TAIL}")
    } else {
        format!("SELECT a.id {inner_from}{order}{TAIL}")
    };
    // Queries built by the round2 visibility rewrite carry the derived
    // folder-visibility join; the rebuilt outer query must include it too.
    let base_from = if predicates.to_ascii_lowercase().contains(" vf.") {
        format!("{BASE_FROM} {}", visibility_folder_join())
    } else {
        BASE_FROM.to_string()
    };
    Some(format!(
        "{select_part} {base_from} WHERE a.id IN ({inner_select}){order}"
    ))
}
