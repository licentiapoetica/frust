(async function() {
    try {
        const raw = localStorage.getItem('f0ck_anon_tombstone');
        const tombstone = raw ? JSON.parse(raw) : null;
        if (tombstone && tombstone.banned) {
            const bView = document.getElementById('banned-view');
            const uView = document.getElementById('unbanned-view');
            if (bView) bView.classList.remove('banned-page-hidden');
            if (uView) uView.classList.add('banned-page-hidden');
            const rEl = document.getElementById('ban-reason-display');
            const eEl = document.getElementById('ban-expires-display');
            // what the server knows about the ban is more exact
            if (bView && 'known' in bView.dataset) return;
            if (rEl && tombstone.reason) rEl.textContent = tombstone.reason;
            if (eEl && tombstone.expires) {
                const until = new Date(tombstone.expires);
                eEl.textContent = isNaN(until) ? tombstone.expires : until.toLocaleString();
            }
        }
    } catch (e) {}
})();
