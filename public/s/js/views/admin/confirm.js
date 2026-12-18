// The dashboard's confirm page (views/admin/confirm.html): the passkey button, and the password
// without leaving the page when it's wrong. Confirmed: on to the page that was asked for.
(function () {
  'use strict';
  var root = document.getElementById('adm-confirm');
  var data = document.getElementById('admin-confirm-data');
  if (!root || !data) return;
  var info = JSON.parse(data.textContent);
  var error = document.getElementById('adm-confirm-error');
  var busy = false;

  function run(confirming) {
    if (busy) return;
    busy = true;
    error.textContent = '';
    confirming()
      .then(function () { location.assign(root.dataset.back || '/admin'); })
      .catch(function (e) { error.textContent = (e && e.message) || 'Not confirmed'; })
      .finally(function () { busy = false; });
  }

  root.addEventListener('click', function (e) {
    if (e.target.closest('#adm-confirm-passkey')) run(function () { return window.f0ckAdminConfirm.passkey(info); });
  });
  root.addEventListener('submit', function (e) {
    var form = e.target.closest('#adm-confirm-form');
    if (!form) return;
    e.preventDefault();
    run(function () { return window.f0ckAdminConfirm.password(info, form.elements.current_password.value); });
  });
})();
