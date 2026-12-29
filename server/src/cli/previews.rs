//! `f0ckm previews`: make the missing small previews of the whole picture ([`crate::media::preview`]).

use super::Args;
use crate::db::RowExt;
use crate::media::preview;
use crate::sql;
use crate::state::AppState;
use anyhow::Result;
use futures::StreamExt;

const AT_ONCE: usize = 8;

pub async fn run(st: &AppState, args: &Args) -> Result<i32> {
    let (dry, mirrored) = (args.flag(&["--dry-run"]), args.flag(&["--mirrored"]));
    let limit = match args.value(&["--limit"]) {
        Some(v) => v.parse::<usize>().map_err(|_| anyhow::anyhow!("--limit needs a number"))?,
        None => usize::MAX,
    };
    let rows = sql!("SELECT id, dest, mime FROM items WHERE active AND NOT is_deleted ORDER BY id DESC").fetch_all(&st.db).await?;
    let paths = st.cfg().paths.clone();
    let (mut todo, mut elsewhere) = (vec![], 0usize);
    for r in rows.iter().filter(|r| preview::has_one(&r.string("mime"))) {
        let Some(id) = r.i64("id") else { continue };
        if paths.t.join(crate::thumbs::preview_file(id)).is_file() {
            continue;
        }
        if mirrored || paths.b.join(r.string("dest")).is_file() {
            todo.push(id);
        } else {
            elsewhere += 1;
        }
    }
    todo.truncate(limit);
    println!("{} preview(s) to make, newest first (Ctrl-C stops; run it again to go on)", todo.len());
    if elsewhere > 0 {
        println!("{elsewhere} item(s) without their file here are left out: made when first needed, or now with --mirrored");
    }
    if dry {
        return Ok(0);
    }
    let (total, started) = (todo.len(), std::time::Instant::now());
    let mut runs = futures::stream::iter(todo).map(|id| async move { (id, preview::ensure(st, id).await) }).buffer_unordered(AT_ONCE);
    let (mut done, mut failed) = (0usize, 0usize);
    while let Some((id, made)) = runs.next().await {
        done += 1;
        if !made {
            failed += 1;
            eprintln!("[NONE] item {id}: no preview, its thumbnail is shown instead");
        }
        if done.is_multiple_of(200) {
            let left = started.elapsed().as_secs_f64() / done as f64 * (total - done) as f64 / 60.0;
            println!("  {done}/{total}, about {} min left", left.ceil());
        }
    }
    println!("\nMade {} preview(s), {failed} without one.", total - failed);
    Ok(0)
}
