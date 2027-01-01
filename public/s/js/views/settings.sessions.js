// Settings: the devices the account is signed in on (server/src/devices.rs). The forms also work as
// plain posts; here they are sent in place.
(function () {
  var root = document.getElementById('settings-sessions');
  if (!root) return;
  var status = document.getElementById('settings-sessions-status');

  function problem(text) {
    status.textContent = text || '';
    status.hidden = !text;
  }

  root.addEventListener('submit', async function (e) {
    var form = e.target;
    e.preventDefault();
    e.stopPropagation();
    var data = form.dataset;
    if (data.ask && window.f0ckAsk && !await window.f0ckAsk(data.ask, { yes: data.yes, no: data.no })) return;
    var btn = form.querySelector('button');
    btn.disabled = true;
    problem('');
    try {
      var res = await fetch(form.getAttribute('action'), {
        method: 'POST',
        headers: { Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': form.elements.csrf_token.value },
        body: new URLSearchParams(new FormData(form))
      });
      var reply = await res.json();
      if (!reply.success) throw new Error(reply.msg);
      // signed out here too: this page is over
      if (reply.redirect) return window.location.assign(reply.redirect);
      form.closest('.settings-session').remove();
    } catch (err) {
      problem((err && err.message) || 'Error');
      btn.disabled = false;
    }
  });
})();
