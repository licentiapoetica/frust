//! `f0ckm setup`: how a new site looks. Asks for the default frontend and, when that is the
//! imageboard (`chan`), for the captcha and a first board; `install.sh` runs it once on a fresh
//! install. Everything can be changed later in the admin panel, and it can be run again.

use super::{Args, read_line};
use crate::boards::ACCESS;
use crate::state::AppState;
use anyhow::{Result, bail};
use serde_json::{Value, json};

pub const OPTIONS: [&str; 6] = ["--frontend", "--captcha", "--board", "--board-name", "--board-access", "--board-rating"];

const CAPTCHAS: [(&str, &str); 3] = [
    ("puzzles", "Puzzles the browser solves by itself (one click)"),
    ("letters", "Moving letters to type in: an AI can't read them from a screenshot; blind visitors can't solve them"),
    ("off", "None: bots can post on boards that are open to everyone"),
];

const RATINGS: [(&str, &str); 2] = [("sfw", "SFW"), ("nsfw", "NSFW: guests don't see it unless the site shows them NSFW")];

fn about(frontend: &str) -> &'static str {
    match frontend {
        "f0ckm" => "the standard one",
        "chan" => "an anonymous imageboard with boards and threads",
        "w0bm" => "the old w0bm",
        "f0ckv2" => "the old f0ck",
        "f0ckgle" => "looks like a search engine",
        "f0ckyou" => "looks like a video site",
        _ => "",
    }
}

type Ask<'a> = &'a mut dyn FnMut(&str) -> Result<String>;

/// One of a numbered list, by its number or name; the first one is the default.
fn choose(ask: Ask, question: &str, options: &[(String, String)]) -> Result<String> {
    println!("{question}");
    for (i, (name, text)) in options.iter().enumerate() {
        println!("  {}) {name}{}{text}", i + 1, if text.is_empty() { "" } else { ": " });
    }
    loop {
        let a = ask("Choose [1]: ")?.trim().to_lowercase();
        let picked =
            if a.is_empty() { options.first() } else { options.iter().enumerate().find(|(i, (n, _))| a == (i + 1).to_string() || a == *n).map(|(_, o)| o) };
        match picked {
            Some((name, _)) => return Ok(name.clone()),
            None => println!("Please type a number from 1 to {}.", options.len()),
        }
    }
}

fn text(ask: Ask, question: &str, default: &str) -> Result<String> {
    let a = ask(&format!("{question} [{default}]: "))?;
    Ok(if a.trim().is_empty() { default.to_string() } else { a.trim().to_string() })
}

fn list(options: &[(&str, &str)]) -> Vec<(String, String)> {
    options.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

pub async fn run(st: &AppState, args: &Args) -> Result<i32> {
    run_with(st, args, &mut |q| read_line(q)).await
}

pub async fn run_with(st: &AppState, args: &Args, ask: Ask<'_>) -> Result<i32> {
    crate::boards::load(st).await;
    // Every address of the site, so a board can't take one (the server has them already)
    let _ = st.router.set(std::sync::Arc::new(crate::routes::build()));
    let mut names = vec![crate::tpl::DEFAULT_FRONTEND.to_string()];
    names.extend(st.tpl.frontends().into_iter().filter(|n| n != crate::tpl::DEFAULT_FRONTEND));

    let asking = args.value(&["--frontend"]).is_none();
    let frontend = match args.value(&["--frontend"]) {
        Some(f) => f.to_string(),
        None => {
            let options: Vec<_> = names.iter().map(|n| (n.clone(), about(n).to_string())).collect();
            choose(ask, "Which frontend do visitors get? (They can switch, and you can change it later.)", &options)?
        }
    };
    if !names.contains(&frontend) {
        bail!("there is no frontend \"{frontend}\"; there are: {}", names.join(", "));
    }
    let chan = frontend == "chan";

    let captcha = match args.value(&["--captcha"]) {
        Some(c) if CAPTCHAS.iter().any(|(k, _)| *k == c) => Some(c.to_string()),
        Some(c) => bail!("--captcha is puzzles, letters or off, not \"{c}\""),
        None if asking && chan => Some(choose(ask, "Which captcha do guests solve before they post (and everyone who registers)?", &list(&CAPTCHAS))?),
        None => None,
    };
    let mut changes: Vec<(&'static str, Value)> = vec![("websrv.frontend", json!(frontend))];
    if let Some(c) = &captcha {
        changes.push(("cap.enabled", json!(c != "off")));
        if c != "off" {
            changes.push(("cap.kind", json!(c)));
        }
    }
    crate::site_config::save(st, &changes).await?;
    println!("Visitors get the {frontend} frontend.{}", captcha.map(|c| format!(" Captcha: {c}.")).unwrap_or_default());

    let fields =
        |slug: &str, name: &str, access: &str, rating: &str| json!({ "slug": slug, "name": name, "post_access": access, "rating": rating, "names": true });
    if let Some(slug) = args.value(&["--board"]) {
        let or = |k: &str, default: &str| args.value(&[k]).unwrap_or(default).to_string();
        let b = fields(slug, &or("--board-name", "Random"), &or("--board-access", "everyone"), &or("--board-rating", "sfw"));
        made(&crate::routes::boards::admin::create(st, &b).await?);
    } else if asking && chan && crate::boards::list(st).is_empty() {
        let a = ask("Make a first board now? [Y/n]: ")?.trim().to_lowercase();
        if matches!(a.as_str(), "n" | "no") {
            println!("Boards are made in the admin panel: /admin/boards");
            return Ok(0);
        }
        let slug = loop {
            let s = text(ask, "Its address, like the b in /b/", "b")?.trim_matches('/').to_lowercase();
            match crate::boards::slug_problem(st, &s) {
                None => break s,
                Some(why) => println!("{why}"),
            }
        };
        let name = text(ask, "Its name", "Random")?;
        let access = choose(ask, "Who may post there?", &list(&ACCESS))?;
        let rating = choose(ask, "What is it rated?", &list(&RATINGS))?;
        made(&crate::routes::boards::admin::create(st, &fields(&slug, &name, &access, &rating)).await?);
    }
    Ok(0)
}

fn made(b: &crate::boards::Board) {
    println!("Made the board /{}/ - {}. More boards and their limits: /admin/boards", b.slug, b.name);
}
