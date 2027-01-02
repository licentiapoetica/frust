# Alternative frontends

There are five: `w0bm` and `f0ckv2` (the old layouts), `f0ckgle` and `f0ckyou` (jokes) and `chan`
(the site as an anonymous imageboard, see "Boards" below).

Besides the default templates in `views/` (the "f0ckm" frontend), the site can render old layouts:
`views/frontends/<name>/` (templates) plus `public/s/fe/<name>/` (their CSS, JS and assets).
`websrv.frontend` picks the site default; visitors switch with `/frontend/<name>` or
`?frontend=<name>` (cookie) when `websrv.frontend_switch` is on. `websrv.frontends` (a list of
names) limits which installed frontends can be picked; empty or missing means all of them, and the
site default is always available (`tpl::frontend_names`).

**Check:** `f0ckm check-frontends` (also run by `cargo test`: `tpl::tests::frontends_follow_contract`).
It must report 0 problems.

## How a page is picked

For a view `X` (e.g. `index`, `item`, `user`), `tpl::render` uses `views/frontends/<fe>/X.html`
if it exists, else the default `views/X.html`.

There are two kinds of pages:

1. **Own pages.** These are the frontend's own templates in its own look: index, item, user,
   comments, upload, search and the like. The frontend gets the same data as the default view; see
   `grep -rn 'tpl::render(' server/src/routes`.
2. **Shared pages.** These are default views that include `shell_header` / `shell_footer`
   (settings, messages, admin, mod, mod_reports, pending, banned, password-change, privacy, encoding). They exist once.
   - A frontend must **not** override them.
   - `tpl::render` passes `shell_header` / `shell_footer` = the frontend's
     `shell/header.html` / `shell/footer.html`, so they show inside the frontend's chrome.
   - `f0ckm check-frontends` lists them.

## What a frontend must provide

**Every page.** A frontend has its own template for every own page, in its own look; none may fall
back to f0ckm's layout: `about`, `comments_user`, `error`, `halls`, `user-halls`, `index`, `item`, `login`,
`notifications`, `ranking`, `register`, `rules`, `search`, `subscriptions`, `tags`, `tags_user`,
`terms`, `upload`, `user` (`tpl::FRONTEND_OWN_PAGES`; `f0ckm check-frontends` reports a missing one).
The shared pages come with the shell (below). Only standalone pages with their own look keep
f0ckm's: the scroller, the maintenance page, forgot-password, the 4chan proxy and the meme creator.
A new page the routes render goes into that list and into every frontend.

**`shell/header.html`** opens a shared page:
- the doctype;
- `<html class="no-js … f0ck-shell">` with the palette variables (below). A script in `<head>` removes
  `no-js`: the shared pages' CSS goes by that exact class (without it their no-JavaScript forms stay
  hidden), also when the frontend has its own class for it (w0bm: `w0bm-nojs`);
- `<head>` with the frontend's own CSS, then `{% include "snippets/shell-head.html" %}`;
- the frontend's navbar and other chrome, each chrome root marked `class="f0ck-shell-chrome"`;
- then `<div class="f0ck-shell-page">` (the page content follows).

**`shell/footer.html`** closes it:
- `</div>` (closing `.f0ck-shell-page`);
- the frontend's footer chrome (also marked `f0ck-shell-chrome`);
- the frontend's own scripts;
- `{% include "snippets/frontend-scripts.html" %}`, then `{% include "snippets/shell-foot.html" %}`;
- `</body></html>`.

**Own pages** include `{% include "snippets/frontend-scripts.html" %}` at the end of `<body>`.
Usually that goes in the frontend's base layout. It provides:
- the page data (`window.f0ckSession`, `f0ckI18n`);
- `f0ck-core.js`;
- for logged-in visitors: `messages.js` (so DM keys exist on every page) and the live events
  (`f0ck-frontend.js`);
- with `enable_global_chat`, for logged-in visitors: the site chat (`snippets/globalchat.html`,
  see "Site chat" below).

**Visitors without an account.** Site settings -> Guests -> "Posting without an account" lets them
comment, tag and upload (`server/src/guest.rs`). They have no session: every template gets
`guest_can` (`comment`, `tag`, `upload`; all false for somebody logged in, scripts:
`window.f0ckSession.guest_can`), so a control for one of the three asks for
`session or guest_can.tag`. The comment part does it itself (`can_post`). The captcha popup
(`snippets/cap-gate.html`) is included for everyone. Polls, files in comments, uploads by link and
private uploads need an account.

**Uploads without an account** confirm the rules and terms: `snippets/upload-tos.html` (in
`snippets/upload-form.html`; an upload form of its own includes it above the button). The dialog they are read
in (`snippets/tos-consent.html`) comes with `snippets/frontend-scripts.html`.

**The small arrow next to a name** (`server/src/name_menu.rs`): profile, uploads, comments, a message; for who
may ban also the post history (`/mod/history/…`) and a ban. Comments have it in the shared part. An item page
puts `{{ name_menu("item", item.id, item_menu) }}` behind the uploader's name, with
`{% from "snippets/name-menu.html" import name_menu %}` (nothing shows when there are no entries). Script and
dialogs come with `snippets/f0ck-core-script.html`, the looks with comment-fx.css.

**Palette.** Set these on `html.f0ck-shell`; they style the shared pages through `/s/css/f0ck-shell.css`:
- `--fe-accent`, `--fe-accent-rgb`;
- `--fe-bg`, `--fe-surface`, `--fe-surface-2`, `--fe-border`;
- `--fe-text`, `--fe-muted`, `--fe-link` (plain links; component links keep f0ckm's colours);
- `--fe-font`, `--fe-heading-font`;
- `--fe-input-bg`, `--fe-radius`;
- `--fe-navbar-h`: the height of a sticky navbar, so sticky parts of the shared pages (the settings
  quick-nav) stay below it.

Frontend-specific fixes for the shared pages go in the frontend's own CSS, scoped to
`.f0ck-shell-page`.

**f0ckm.css `!important` rules.** f0ckm.css sets a few generic class names with `!important`:
`.navbar`, `.navbar-brand` (a sticky flex bar, a 40px brand), the dropdown arrows
(`.nav-link::after`), `.pagination`, and the page background and hidden scrollbars on
`html`/`body`. Variables like `--nav-bg` also come from f0ckm.css. Unlayered frontend CSS cannot
override layered `!important` declarations. So on shell pages, a frontend whose chrome uses those
class names restores its own values with `!important` in its shell CSS, inside
`@layer f0ck-shell-important { … }`. That layer is declared before f0ckm, so its important
declarations win. Examples: `public/s/fe/w0bm/css/w0bm-shell.css` and `public/s/fe/f0ckv2/css/f0ckv2-shell.css`.

**Onara viewer (optional).** With Onara on (settings, `f0ck_onara` cookie, `onara` config), an item
URL renders the grid page that contains the item, with the item over it (`routes/index.rs`
`onara_page`). A frontend opts in by having its own `ajax-item.html`, the item box on its own:
- `index.html` gets `is_onara_item`, `onara_item_html` (that box, rendered with the item's data) and
  the grid of the page it is on (`is_onara_active` on the item's thumbnail);
- it shows the box over the grid, with a close link to the grid page; prev / next / random stay the
  item's own links (f0ckv2: `index.html`, `snippets/item-body.html`, `.v2-onara` in f0ckv2.css).

Without `ajax-item.html` (w0bm), items always open on their own page and the settings page hides the
Onara toggle (`frontend_onara`, `tpl::frontend_has_onara`).

**Previous / next on the item page.** Items go newest first, as in the grid and f0ckm: previous
(left, `←`) is the newer item and next (right, `→`) the older one, so the newest item only has a next.
The route's data is named by id, the other way round: previous is `pagination.next`, next is
`pagination.prev`; `pagination.cheat` (the
items around it) is in page order, newest first. Keys, wheel, swipes,
media keys and autonext follow the links (`v0ck.js` clicks `#next` when a video ends), and deleting
an item goes on to its next one. Grid pages aren't turned around: there `pagination.next` is the
next page (f0ckv2 shows them at the bottom centre like f0ckm, and none on an item page:
`snippets/header.html`). w0bm's "← first" is the very first upload (`pagination.start`, the oldest) and "last →" the latest
(`pagination.end`), each hidden on that item. `pagination.start` is never item 0 (kept for meme
reasons; prev / next still reach it): "first" is item 1 then. Item ids in `pagination` are strings,
so item 0 isn't false in `{% if pagination.prev %}`. Covered by `tpl::tests::item_nav_goes_newest_first_in_every_frontend`.

**Recommendations (optional).** A frontend that lists recommendations on its item page (f0ckm's
recommendations tab, `/api/v2/recommendations`) has `snippets/recommendations.html`. The item routes
then render the first page into the page as `recommendations` (the API's items, without the item
itself; `routes/index.rs` `add_recommendations`, `tpl::frontend_has_recommendations`), so the list
works without JavaScript. With JavaScript the frontend asks the API again with the visitor's
interests (`f0ckInterestEngine.getTopAffinities()`, f0ck-core.js: `session_tags` /
`session_creators`) and loads more with `continuation=1`, as sidebar-activity.js does; it starts the
interest tracking on its item page with `f0ckInterestEngine.startTrackingItem({ itemId, tags,
creator })`. f0ckyou: `snippets/recommendations.html`, the "Up next" part of f0ckyou.js.

**Item tools (the uploader and staff).** f0ckm's info box (`snippets/info-modal.html`) is what an
item's owner and the staff can do with it; a frontend's item page offers all of it, as plain forms
(f0ckgle / f0ckyou: the `#edit` dialog): title (`/api/v2/items/:id/title`), visibility
(`/api/v2/item/visibility`: public / unlisted / private, 451 for staff only, `can_manage_item`,
`is_mod_or_admin`), expiration (`/api/v2/items/:id/expiry`, presets and `custom` with
`expiry_amount` + `expiry_unit`, if `enable_expiring_uploads`), the file's details and similar uploads
(`item.show_repost_row`, `item.reposts`), a new thumbnail (`/api/v2/items/:id/rethumb`), another
file in place of its own (admins only, `can_replace_file`: set `rv` and include `snippets/replace-file.html`; mark the
page's texts about the file with `data-f0ck-file="size|dims|mime|codec|name|cover" data-item="<id>"`, f0ck-core.js keeps
them and the player up to date) and tag
suggestions from the file's metadata (`can_extract_meta`). For those the item page with `?meta=1`
gets `meta_fields` (the texts, each one an add-tag form) or `meta_error` (`routes/index.rs`,
`apiv2/index/meta.rs` `item_fields`), so they work without JavaScript; with it the frontend fetches
that render and shows its dialog in place (f0ckyou.js / f0ckgle.js `data-*-meta`).

**Player and blurred background (optional).** f0ckm's video player is `/s/js/v0ck.js` +
`/s/css/v0ck.css` (`new v0ck(video)`; f0ckv2, f0ckyou). Its settings menu calls
`window.toggleBackground` / `window.toggleAutoplay` when they exist. f0ckm's blurred item background
for a frontend is `/s/js/f0ck-bg.js`: a `<canvas id="bg">` (the admin's tuning in
`data-tuner="{{ audio_tuner_json }}"`) placed by the frontend's CSS behind a see-through page and faded
with `fader-in` / `fader-out`; `f0ckBackground.start({ media, thumb })` draws the video's frames,
a picture or Flash's `ambientCanvas` with f0ckm's tuning and switch (`show_background`), and defines
`window.toggleBackground` (f0ckyou: item.html, f0ckyou.js).

**Site chat.** The chat widget (`/s/js/globalchat.js`) comes with `snippets/frontend-scripts.html`;
its structure is `/s/css/globalchat.css`, included in the frontend's `<head>` before its own CSS with
`{% include "snippets/globalchat-head.html" %}`. Each frontend skins it in its own CSS, in its look:
globalchat.js sets `html.gchat-skin-<frontend>`; set the `--gc-*` colour variables (top of
globalchat.css) on that class and restyle the rest with `html.gchat-skin-<frontend> #gchat-…`
(f0ckgle: an AI assistant, f0ckyou: live chat, f0ckv2: IRC, w0bm: bootstrap panels,
chan: messages like the replies of a thread). Own texts
(title, chip, placeholder, greeting, small print, the reopen button, the online count, the sparkle
icon) go in `views/frontends/<fe>/snippets/chat.html` as `<script type="application/json"
id="gchat-skin-texts">` (optional; f0ckgle's is the complete example). The widget sits outside the
page part of `<body>`, so page swaps keep it. On phones (≤ 600px) the collapsed chat is the launcher button
(`#gchat-reopen-bubble`, also the reopen button on desktop) and the open chat is full screen
(`html.gchat-m-open`): the skin applies there too, so check it at phone width; a frontend's fixed bars
must stay below z-index 100000.

**Light and dark (optional).** A frontend with both a light and a dark look (f0ckgle, chan: light by
default, f0ckyou: dark by default) lets visitors pick Light, Dark or Device:
- the choice is the `scheme` cookie (`light`, `dark`, `auto`; none = the frontend's own), set by
  plain links to `/scheme/<light|dark|auto|default>` (routes/theme.rs; they go back to the page, so
  they work without JavaScript). Templates get it as `color_scheme` ("" without a choice).
- `<html>` carries `data-scheme="{{ the choice, else the frontend's own }}"`,
  `data-scheme-default="light|dark"` and the class `scheme-<the same>`. In `<head>`, before the
  CSS, `<script src="/s/js/scheme-early.js">` resolves `auto` to `scheme-light` / `scheme-dark`
  (following the device while the page is open), sets f0ckm's `theme="light"` on shared pages
  (`html.f0ck-shell`) when light, and updates `<meta name="theme-color" data-light="…" data-dark="…">`.
- The CSS: the frontend's own palette on `:root`, the other one on `html.scheme-<other>` and again
  inside `@media (prefers-color-scheme: <other>) { html.scheme-auto { … } }` (no JavaScript). Set
  `color-scheme` with it, so form controls and scrollbars follow.
- The switch: links `<a href="/scheme/dark" data-scheme-set="dark">` (scheme-early.js switches in
  place and marks the current one with `aria-current`; render `aria-current` on the server's choice
  too). Listen to `f0ck:scheme` (`detail.scheme`, `detail.resolved`) for anything else to redo.

chan goes further: `snippets/style-select.html` ("Style:" under a thread, in the footer elsewhere) offers
the classic board styles and every theme of `f0ckm.css` (`ch_styles`, `ch_style`: server/src/chan_style.rs;
the `ch_style` cookie, set by `/scheme/chan?style=<name>`; colours in `css/styles.css` by
`<html data-style>`). Each style is light, dark or auto and sets `data-scheme` itself. A new theme in
`f0ckm.css` needs a style there too (`chan_style::tests::all_themes_are_styles`).

**Lists** (called halls in the code: the `hall*` data, the database, the `halls_enabled` switches). Visitors see
*lists* (f0ckyou: *playlists*), each frontend in its own look. The page addresses are `/lists`,
`/list/<slug>`, `/user/<name>/lists` and `/user/<name>/list/<slug>`; the old `/halls`, `/h/…`,
`/user/<name>/halls` and `/user/<name>/hall/…` redirect there for good (routes/halls.rs `list_url`).
- Pictures: a list's own uploaded picture, else (like tags) up to three of its f0cks' thumbnails side
  by side, else its name on a colour of its own (routes/halls.rs; rebuilt when its f0cks change).
  Site list: `/list_image/<slug>?m=<mode>&v=<image_v>`; a user's: below. `image_v` changes with the
  picture (the own picture's time, else the count and newest f0ck), so browsers don't keep an old one.
- `halls.html`: the site's halls (`hallsList`, each with `image_v`). The grid of one hall (`/list/<slug>`,
  `/user/<name>/list/<slug>`) is `index.html` with `tmp.hall` / `tmp.userHall`.
- `user-halls.html` (`/user/<name>/lists`, routes/user_halls.rs `list_halls`): a user's own halls.
  Data: `hallsList` (`id`, `slug`, `name`, `description`, `is_private`, `custom_image`,
  `total_items`), `user` (the profile: `user`, `display_name`, `avatar`, `avatar_file`,
  `username_color`, `banner_*`), `ownerUser`, `isOwner`, `can_manage` (the owner or an admin) and
  `manage_qs` (`?user_id=<id>` when an admin manages someone else's: append it to every action URL).
  The picture of a hall is `/user_list_image/<ownerUser.id>/<slug>?v=<image_v>`, its grid
  `/user/<name>/list/<slug>`. With `can_manage` the page offers, as plain forms with `back`:
  - new hall: `POST /api/v2/me/lists` (`name`, optional `description`, `is_private`);
  - edit: `POST /api/v2/me/lists/<slug>` (`name`, `description`, `is_private` = `1` / `0`: send an
    explicit value, e.g. two radios or a hidden `0` before the checkbox);
  - delete: `POST /api/v2/me/lists/<slug>/delete` (ask first: a `:target` confirmation without
    JavaScript, an in-page one with it; never `confirm()`);
  - picture (with `enable_userhall_image_upload`): `POST /api/v2/me/lists/<slug>/image`,
    multipart with `file`, `csrf_token` and `back` fields; remove it with
    `POST /api/v2/me/lists/<slug>/image/delete` (only when `custom_image`).
  With JavaScript these go through `fetch` and the page updates in place (re-render the list from
  a fresh `fetch` of the page, as f0ckgle/f0ckyou do).
- **The item's halls dialog.** Every item page lets members put the item into their halls (and staff
  into the site's), as a `:target` dialog of plain forms:
  - `my_hall_choices` (members): `slug`, `name`, `is_private`, `total_items`, `has_item`. Per hall
    a form to `POST /api/v2/me/list-items` (`item_id`, `hall`, `action` = `add` / `remove`, the
    opposite of `has_item`); a new hall with the item in it: the same endpoint with `new_name`
    and no `hall`.
  - `hall_choices` (staff only, `is_mod_or_admin`): `slug`, `name`, `has_item`. `POST
    /mod/lists/add` or `/mod/lists/remove` (`id` = the item id, `hall`).
  - a link to `/user/<session.user>/lists` to manage them.
  Both lists come with full page loads only (`routes/index.rs` `add_hall_choices`).

**Pages only one frontend has (optional).** A page that belongs to one frontend's joke or look
(f0ckgle: `howsearch.html`, "How Search works" at `/help`) is not an own page the others
must copy. Its route checks `tpl::frontend_has_view(st, req, "<view>")` and answers 404 when the
visitor's frontend has no such template; it is not in `tpl::FRONTEND_OWN_PAGES`. chan's board pages
are the other case, see "Boards".

**Boards (only chan).** The boards of the admin panel (`/admin/boards`, server/src/boards/) have their
pages in a frontend that brings the views `board` and `board-thread`
(`tpl::frontend_has_view(st, req, "board")`). A thread is a normal item and a post one of its
comments, so the other frontends need nothing for them: there `/<board>` leads to `/` and
`/<board>/thread/<no>` to the item page, `/<item>#c<no>`. In chan an item on a board leads to its
thread. The rating is the board's: its threads carry that rating tag and nobody changes it on the
thread (`boards::lifetime::sync_ratings`). The data (server/src/routes/boards/pages.rs, the JSON in view.rs):
- Every page of such a frontend gets `boards_nav`: `[{name, boards: [{slug, name, description, nsfw,
  locked}]}]`, by category; `locked`: not for this visitor. The homepage (`index.html` without a
  listing) gets `boards_home`: `boards` (the same), `popular` (threads, answered last), `stats`
  (`posts`, `threads`, `users`).
- `board.html`: `ch_view` = `index` (`/<board>`, `/<board>/<page>`), `catalog` or `archive`; `board`
  (its settings, also `rules`, one per line, and `style`, the one without a pick; `nsfw`, the allowed `mimes`, `account_name`: the name this visitor's posts get when they don't type one, which only admins can there, or null), `boards`, `threads`, `page` / `pages`, `order` (`bump`,
  `last`, `created`, `replies`, `files`) and `search` (catalog), `ch_staff`, `post_problem` (why this
  visitor can't post, or null), `ch_lookup` (may ban: the ban dialog and the author's page), `ban_note` (the usual text under a banned post), `ch_banner` (one of the board's `banners`, at random, or null), `board_captcha` (the visitor has to solve one with the form; a board with its own captcha, `board.captcha`, also sets
  `captcha_board` = `letters` and `nojs_captcha_id`), `page_meta`.
- Captchas, on every page: `captcha_register`, `captcha_login`, `captcha_report`, `captcha_upload`, `captcha_comment`, `captcha_tag`
  and `captcha_board` are the kind this visitor gets in that place (guests can have
  their own default, `cap.kind_guest`), `puzzles`, `letters` or empty (none there). A form shows its
  own with `{% with cap_kind = captcha_report, cap_class = "js-only" %}{% include "snippets/cap-widget.html" %}{% include "<the frontend's cap-image.html>" %}{% endwith %}`,
  and the page loads the scripts with `{% with cap_kinds = [captcha_report] %}{% include "snippets/cap-scripts.html" %}{% endwith %}`.
  The widget is `<cap-widget>` or `<cap-letters>`, so scripts and CSS look for both: `:is(cap-widget, cap-letters)`.
- `board-thread.html`: the same with `ch_view` = `thread`, plus `thread`, `posts`, `can_reply` and `og_image`.
- A thread: `no` (the opening post's number), `item_id`, `board`, `board_name`, `nsfw`, `url`, `title`,
  `teaser`, `sticky`, `locked`, `archived`, `archived_at`, `expires_at`, `replies`, `files`, `posters`,
  `last_no`, `bumped`, `bump_limit` / `image_limit` (reached), `page`; on the index also `op`, `last` (the
  last replies), `omitted`, `omitted_files`.
- `thread.watched` (the thread's page, logged in): the account follows it. Watching a thread is a normal
  subscription (`comment_subscriptions`, `POST /api/v2/boards/subscribe`), so replies send notifications;
  chanx.js keeps its watcher the same as `GET /api/v2/boards/watched`.
- Every board numbers its posts from 1: a number needs its board (server/src/boards/numbers.rs).
- A post: `no` (its number on the board), `id` (the comment's, for reports and the anchor `#c<id>` the site's
  own links lead to; the post's own is `#p<no>`), `thread` (its thread's number), `item_id`, `board`, `op`, `subject`, `name`, `trip`,
  `capcode`, `ban_note` (what moderators wrote under it, or empty), `poster_id`, `time`, `iso`, `date`, `html`, `quotes`, `backlinks`, `you`, `deletable` (theirs, and an account's or with a password), `url`, `files`
  (`url`, `thumb`, `name`, `ext`, `size`, `bytes`, `mime`, `kind`, `w`, `h`, `tw`, `th`, `hash`, `spoiler`). It never
  says who wrote it: only staff find out, at `/mod/boards/post/<board>/<no>`.
- Without JavaScript: `?quote=<no>` fills the form with `>>no`, `?report=<no>` is the post to report. Forms send `board` with the number.

**Boards next to the site** (`websrv.boards_everywhere`, `boards::apart`): with chan not the only
frontend, the board pages always render as chan (`tpl::BoardsPage`), for everyone, and `/boards`
(chan's `boards.html`, with `boards_home`) is their front page. chan itself isn't offered any more unless
it is ticked in the frontends or is the site's own.
- `boards_apart` is true in every frontend when there are boards to link to: each one has a link to
  `/boards` in its menu (`nav.boards`).
- Threads aren't in any listing of the site; `/<item>` leads to the thread. A new one is the live event
  `new_thread` instead of `new_item`, which only chan's board pages listen to (the `live` hook).
- A thread without a file (the board's `text_threads`): its item has a stand-in picture, and the thread's
  data has no file. Pages must cope with an opening post without `files`.

**Settings preferences (optional).** A frontend that only uses some of the preferences lists them in
`settings-prefs.html` (`{% set prefs = ["language", "show_motd", …] %}`, keys: the
`"…" in fe_prefs` tests in `views/settings.html`). The settings page then shows only those
(`frontend_settings_prefs`, tpl.rs); a group left empty is hidden. Without the file every
preference shows. w0bm: `views/frontends/w0bm/settings-prefs.html`.

**Hooks.** Set them in the frontend's main script; all are optional:

```js
window.f0ckFrontend = {
  itemId,            // id of the item on screen, if any
  flash(message, type, link),  // show a message ('success' | 'error' | 'info'); shared scripts call showFlash/flashMessage.
                     // Text only: fill the element with f0ckFlashText(el, message, link) (f0ck-core.js)
  notify(data),      // a notification arrived: refresh the notification badge/list
  comments(data),    // comments of data.item_id changed (the comment section updates itself);
                     // for anything else the page shows of them
  seek(seconds),     // a play time in a comment was clicked, if the shared script can't find the player
  newItem(data),     // a new upload went live ({id, slug, tag_id, username, mime, …}): add it to the grid
  dmBadge(),         // a DM arrived and messages.js isn't loaded
  reconnected(),     // the live socket came back: events may have been missed
  motd(text),        // the MOTD changed
  brand(url, text),  // the navbar brand changed: url (image, null = removed) or text, the other undefined
  live(msg),         // any other live event ({type, data}), e.g. a frontend's own (f0ckyou: fy_brand)
};
```

**Skipping fast with next / prev** (`f0ckSkim`, f0ck-core.js). Next or prev pressed again while an item is
still loading drops that load and shows the next item's preview (the whole picture, small; its thumbnail until there is one) over the player at once; only the item
the visitor stops on is loaded. The items ahead come from `/ajax/near/<item>`. For it the item page needs:

- `#prev` / `#next`, `.nav-prev` / `.nav-next` or `data-step="prev"` / `data-step="next"` on its links. Keys
  click the link, they don't load the address themselves.
- the player in one of the boxes `MEDIA` in f0ck-core.js names (a new frontend adds its own).
- a frontend that swaps pages in place: `window.f0ckSkimHost = { busy(), cancel(), go(url, dir), cube(), frame() }` (what each
  does: f0ck-core.js) and a call of `window.f0ckSkim?.ready()` once a page is shown.

The site's name is `domain`, absolute links to the site begin with `site_origin` (`{{ site_origin }}/123`, never
`https://{{ domain }}/123`): on the .onion address the admin can give the site another name (`websrv.onion_title`).

The DM badge: `messages.js` updates `#dm-badge` when the frontend has one.

The navbar brand (image and text from the admin panel, templates get `custom_brand_image` and
`custom_navbar_brand_text`): mark them `<img data-brand-img>` and
`<span data-brand-text data-text="{{ custom_navbar_brand_text }}" data-fallback="{{ domain }}">`
inside `.navbar-brand`, and `f0ck-core.js` keeps them up to date. The text sits next to the image;
with neither, the site name shows.
chan has a picture of its own instead: `chan_image` (setting `websrv.chan_image`, else the brand image, else
empty), and a heading text of its own: `chan_name` (`websrv.chan_name`, else the domain; empty when
`websrv.chan_name_show` is off). It links nowhere to the classic pages (uploads, tags, lists, ranking, random, search): they only
work by address there.

The visitor's website font (settings, key `font` in `settings-prefs.html`): templates get
`user_font_css`, a stylesheet declaring the chosen family as `'CustomUserFont'` (empty without a
choice). Link it in the head with `id="user-font-css"`, put a class on `<html>` when it is set, and
give that class a `font-family: 'CustomUserFont'` rule that spares the frontend's icon fonts (w0bm:
`.w0bm-user-font` in w0bm-fe.css). Name the class in `<html data-user-font-class="…">`: settings.js
swaps the stylesheet and sets that class when the font or its weight is changed live. Without the
attribute nothing is applied live (never add f0ckm's `header-font-user`: f0ckm.css is layered into
the shell and its rule would force Font Awesome 6 onto the frontend's icons). The chosen weight is
declared as the normal weight (crate::fonts::Family::faces_at), so no CSS weight changes are needed.
The text size (`user_font_size`, a percent) is chosen per frontend (`user_options.font_sizes`, keyed
by frontend name; the settings page saves it for the frontend it is shown in; a frontend without
an entry has the default size, never another frontend's). It is a
`user-fs-<percent>` class on `<html>`: give each
size in crate::fonts::SIZES a rule (f0ckm, f0ckgle, f0ckyou and chan scale the root font size, w0bm and f0ckv2 zoom the
body; `tpl::tests::text_sizes_have_css` checks them all).

## Rules

- **Thumbnails.** Their file names can't be told from an item's number (`server/src/thumbs.rs`), so
  nothing may build `/t/<id>.webp`. In templates: `{{ thumb_url(item.id) }}` (`thumb_url(item.id, true)`
  for the blurred one; also for avatars that are an item: `thumb_url(user.avatar)`), only for items the
  visitor may see. In scripts: the server sends `thumb` with items, notifications, comments and live
  events and `avatar_thumb` next to `avatar`; `f0ckThumb(item)` takes it, or looks a number up
  (`/api/v2/thumb/<id>`), `f0ckBlurThumb(url)` gives the blurred address.
- **Back and forward.** A frontend whose script changes pages in place leaves a `popstate` alone when
  `window.f0ckPageMoves?.(location.pathname)` is true: the messages page switches conversations by
  itself.
- **Shared client code.** It lives in `public/s/js/f0ck-core.js`: CSRF token, `escHTML`,
  time-ago, `ModAction`, and `F0ckLive`, the one live WebSocket. f0ckm.js uses it too.
  - Frontends never copy it and never open their own socket.
  - When f0ckm.js gets a helper that shared scripts call, move it to `f0ck-core.js` or give it a
    fallback there.
- **Comments under an item are one shared part** in every alternative frontend; only the look and
  the wording are the frontend's own. (f0ckm keeps its own: public/s/js/comments.js renders and
  runs them with JavaScript, `views/snippets/comments-static.html` and `comment-input.html` are its
  server copies for visitors without it, from the same `comment_section`.)
  - Data: `comment_section` (server/src/routes/comments.rs `comment_section`), the text already
    rendered to HTML on the server (server/src/comment_render.rs: Markdown-ish text, greentext,
    `>>id`, mentions, play times, embeds, spoilers, effects).
  - Template: the frontend's own snippet sets `cm` (wording, `class`, and layout options: `avatars`,
    `icons`, `banners`, `form_first`, `collapsible`, `flat`, `replied_by`, `text_class`, `id_prefix`) and includes
    `views/snippets/comments/section.html`. Its CSS styles the `cm-*` classes; `/s/css/comments.css`
    has only how they work. Examples: `views/frontends/*/snippets/comments.html`.
  - `comments-fragment.html` in the frontend's folder includes that snippet: the script swaps parts
    in from `GET /api/comments/<id>/html`, rendered by it.
  - Script: `/s/js/comments-shared.js` (with `/s/js/emoji-picker.js` for the picker) does everything
    with JavaScript: posting, reply in place, quote, edit, pin, lock, delete, report, sort,
    attachments, the captcha, hover previews of `>>id`, play times, danmaku, live events
    (f0ck-frontend.js calls `f0ckComments.live` / `refresh`). A frontend that swaps page content in
    place calls `window.f0ckComments.init()` afterwards. After each refresh the section fires
    `f0ck:comments` (`detail.count`).
  - Without JavaScript everything is a plain form or link (`?reply=`, `?csort=`, `#edit-c<id>`).
  - A frontend with in-place navigation must not take the comment links (`?reply=`, `?csort=`,
    play times) before comments-shared.js does: listen on `window`, not `document`.
  - **The one exception, on purpose: board threads in chan.** Their posts have files, names, subjects
    and no authors, and the page is built around them, so they have their own templates
    (`board-thread.html`, `snippets/posts.html`, `snippets/postform.html`), script (`js/chanx.js`) and
    endpoints (`/api/v2/boards/…`). Uploads that aren't on a board use the shared part in chan too.
    Don't take it as a pattern for other frontends.
- **Comment text effects** (`[rb]` `[reich]` `[krebs]` `[glitch]` `[badapple]`) look the same everywhere.
  - The server renders them for the item comments (`comment_fx`, server/src/routes/comments.rs);
    renderers in the browser (the user comments pages, DMs) run their escaped HTML through
    `window.f0ckCommentFx` (f0ck-core.js).
  - Pages with comments load `/s/css/comment-fx.css`, plus `/s/css/glitchfx.css` and
    `/s/js/glitchfx.js` for `[glitch]`. GlitchFX picks up comments added later by itself.
  - A new effect goes into all three places: `F0CK_COMMENT_FX`, `COMMENT_FX` and comment-fx.css.
  - w0bm keeps its own classes for the first three (its theme CSS); `[glitch]` is shared.
  - `[badapple]` (`.cfx-badapple`) starts Bad Apple!! when clicked, like a link to `#bad-apple`
    (f0ck-core.js; switched by `websrv.bad_apple`). A MOTD shown as plain text goes through
    `window.f0ckMotdLinks(el)` after every change, so `[label](#bad-apple)` becomes that link
    (Markdown renderers make it themselves).
- **Exclude-tag button** next to each tag of an item (not the rating tags): a plain form
  `.f0ck-exclude-form` posting to `/api/v2/settings/excluded_tags` (`remove=1` when the tag is
  excluded already), so it works without JavaScript. f0ck-core.js sends it with fetch and updates
  every such form on the page; tag lists a script rebuilds get it from `f0ckAddExcludeButton`.
  Markup in f0ck-core.js; the frontend's CSS shows `.f0ck-excl-off` / `.f0ck-excl-on`
  (w0bm: partials/tags.html, f0ckv2: snippets/item-body.html).
- **Quick upload** ("u", a file dropped anywhere) is f0ckm's upload dropdown in every frontend but
  chan (which sets `no_quick_upload` before including frontend-scripts.html):
  `snippets/upload-modal-frontend.html` (from frontend-scripts.html) with upload.css,
  upload-modal.css and Font Awesome 6 in a layer (fa-layered.css). The frontend's CSS gives
  `#upload-drag-modal, #drop-overlay` f0ckm's colour variables (`--accent`, `--accent-rgb`, `--bg`,
  `--bg-form`, `--white`, `--text`, `--navbar-h`, ...), see w0bm-fe.css / f0ckv2.css.
- **Changing a shared page** (`views/settings.html`, `views/admin/*`, …) needs nothing per
  frontend: it renders in every shell.
  - Keep its markup working without f0ckm.js: no f0ckm.js-only globals unless `f0ck-core.js`
    has them.
  - Look at it in one alternative frontend.
- **Changing what a route passes to a view.** Own pages of every frontend use that data, so
  grep `views/frontends/*/<view>.html` and update them. The fallback only covers whole pages.
- **New user-facing features on own pages** (item page, grid, comments) need adding to each
  frontend's own page, in its style. Otherwise the feature doesn't exist there.
- The usual rules (CLAUDE.md) apply:
  - no inline scripts;
  - CSS in files;
  - everything works without JavaScript;
  - with JavaScript everything is live: actions (comments, replies, favs, tags, ratings, reports, ...)
    go through `fetch` and update the page in place, never by reloading it. f0ckgle does it generically:
    (chan the same with `ch-`): its forms are marked `.fg-ajax` and the regions they change `data-fg-live`, which f0ckgle.js swaps
    in from a fresh render of the page.

  Old frontends keep their original CSS, rounded corners included.
