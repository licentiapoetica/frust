/*
 * f0ck-frontend.js: live events for the alternative frontends (views/frontends/*), which don't load
 * f0ckm.js. Loaded by snippets/frontend-scripts.html after f0ck-core.js, for every visitor (guests
 * too, like f0ckm.js: live comments and new uploads).
 *
 * It starts the shared live socket (F0ckLive) and does what f0ckm.js does with the events that are
 * the same everywhere (DMs, presence, emojis, MOTD, brand image, bans, profile updates). What looks
 * different per frontend goes through its hooks (all optional), set in the frontend's own script:
 *
 *   window.f0ckFrontend = {
 *     itemId,            // id of the item on screen, if any
 *     notify(data),      // a notification arrived: refresh the notification badge/list
 *     comments(data),    // comments of data.item_id changed (the comment section updates itself,
 *                        // comments-shared.js); for anything else on the page that shows them
 *     newItem(data),     // a new upload went live ({id, slug, tag_id, username, mime, ...}): add it to the grid
 *     dmBadge(),         // a DM arrived and messages.js isn't loaded: refresh the DM badge
 *     reconnected(),     // the socket came back after a drop: events may have been missed
 *     live(msg),         // any other event ({type, data}), e.g. a frontend's own (f0ckyou: fy_brand)
 *     flash, motd, brand // see f0ck-core.js
 *   }
 *
 * Contract: views/frontends/README.md.
 */
(() => {
  'use strict';
  if (window.__f0ckFrontendLive || !window.F0ckLive || !('WebSocket' in window)) return;
  window.__f0ckFrontendLive = true;

  const fe = () => window.f0ckFrontend || {};
  const hook = (name, ...args) => {
    const fn = fe()[name];
    if (typeof fn !== 'function') return;
    try { fn(...args); } catch (err) { console.error(`[f0ckFrontend.${name}]`, err); }
  };
  // System notifications need an explicit acknowledgement (as in f0ckm.js)
  const SYSTEM_NOTIFS = ['item_deleted', 'deny', 'admin_pending', 'report', 'warning'];

  let wasOpen = false;
  window.F0ckLive.onOpen(() => {
    if (wasOpen) {
      window.f0ckComments?.refresh();
      hook('reconnected');
    }
    wasOpen = true;
  });

  let readLater = false;
  window.F0ckLive.onMessage((msg) => {
    const data = msg.data || {};
    switch (msg.type) {
      case 'banned':
        try {
          document.cookie = `f0ck_banned=${encodeURIComponent(JSON.stringify({ banned: true, reason: data.reason, expires: data.expires, until: data.until }))}; Path=/; Max-Age=31536000; SameSite=Lax`;
        } catch (e) { /* ignore */ }
        location.href = data.redirect || '/banned';
        break;
      case 'notify': {
        // A comment notification for the item on screen is already read
        const itemId = fe().itemId;
        if (itemId && String(data.item_id) === String(itemId) && !SYSTEM_NOTIFS.includes(data.type)) {
          const read = () => fetch(`/api/notifications/item/${itemId}/read`, { method: 'POST', keepalive: true, headers: { 'X-CSRF-Token': window.getCsrfToken() } }).catch(() => {});
          // in a tab nobody looks at it stays unread until they do
          if (document.hidden) {
            if (!readLater) {
              readLater = true;
              document.addEventListener('visibilitychange', () => { readLater = false; read(); }, { once: true });
            }
            hook('notify', data);
          } else read().then(() => hook('notify', data));
        } else {
          hook('notify', data);
        }
        break;
      }
      // a message was sent from another tab, edited, deleted or read (messages.js, views/messages.js)
      case 'dm_update':
        window.dispatchEvent(new CustomEvent('dm:update', { detail: data }));
        break;
      case 'private_message': {
        // messages.js appends it to an open conversation and marks it read
        window.dispatchEvent(new CustomEvent('dm:incoming', { detail: data }));
        const dm = window.DMSystem;
        if (dm) {
          const thread = document.getElementById('dm-thread');
          const other = thread ? parseInt(thread.dataset.otherId, 10) : null;
          const viewing = thread && other && Number(data.sender_id) === other && !document.hidden;
          if (!viewing && typeof dm.incrementDmBadge === 'function') dm.incrementDmBadge();
          if (typeof dm.refreshDmBadge === 'function') dm.refreshDmBadge();
        } else {
          hook('dmBadge');
        }
        break;
      }
      // the site chat (globalchat.js) and the DM presence dots (messages.js)
      case 'global_chat':
      case 'global_chat_delete':
      case 'global_chat_background':
      case 'global_chat_topic':
      case 'global_chat_presence':
        document.dispatchEvent(new CustomEvent(`f0ck:${msg.type}`, { detail: data }));
        break;
      case 'global_chat_clear':
        document.dispatchEvent(new CustomEvent('f0ck:global_chat_clear'));
        break;
      case 'comments':
        // poll votes and deletions are redrawn in place by f0ckPoll (f0ck-core.js)
        if (data && (data.type === 'poll' || data.type === 'poll_deleted')) break;
        // the item's comment section (comments-shared.js), then the frontend's own hook (e.g. a count)
        window.f0ckComments?.live(data);
        hook('comments', data);
        break;
      case 'new_item':
        hook('newItem', data);
        break;
      case 'emojis_updated':
        window.dispatchEvent(new CustomEvent('f0ck:emojis_updated'));
        document.dispatchEvent(new Event('f0ck:emojis_updated'));
        break;
      case 'motd':
        if (typeof window.updateMotdUI === 'function') window.updateMotdUI(data.motd);
        break;
      case 'brand_image':
        if (typeof window.applyBrandEvent === 'function') window.applyBrandEvent(data);
        break;
      case 'profile_update':
        if (window.f0ckSession && data.user_id === window.f0ckSession.id) {
          for (const k in data) if (k !== 'user_id') window.f0ckSession[k] = data[k];
        }
        break;
      default:
        hook('live', msg);
        break;
    }
  });

  window.F0ckLive.start();
})();
