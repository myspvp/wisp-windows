// Saved passwords. On the Mac this runs in a world of its own: the page can neither see it nor call the
// program. On Windows keys_win.js wraps it. Top page of https sites only (and this computer's own).
(() => {
  if (location.protocol !== 'https:' && !['localhost', '127.0.0.1'].includes(location.hostname)) return;
  const ask = (message) => webkit.messageHandlers.wispKeys.postMessage(JSON.stringify(message));
  const shown = (e) => !e.disabled && e.getClientRects().length > 0 && getComputedStyle(e).visibility !== 'hidden';
  const boxes = () => [...document.querySelectorAll('input[type=password]')];
  // The name box: the last shown text box before the password box, in the same form. Sign-ins that ask the name
  // on an earlier step often keep it in a hidden one marked as such, or one that only holds the address (Google).
  const nameBox = (password) => {
    const all = [...(password.form || document).querySelectorAll('input')];
    return all.slice(0, all.indexOf(password)).reverse().find((e) => ['text', 'email', 'tel'].includes(e.type) && shown(e))
      || document.querySelector('input[autocomplete~=username]')
      || [...document.querySelectorAll('input[type=email], input[name=identifier]')].find((e) => e.value);
  };

  let sent = '';
  const save = () => {
    const password = boxes().filter((e) => e.value).pop(); // the last one: the new password on a change form
    if (!password) return;
    const user = nameBox(password)?.value ?? '';
    if (sent === user + '\n' + password.value) return;
    sent = user + '\n' + password.value;
    ask({ k: 'save', user, password: password.value });
  };
  addEventListener('submit', save, true);
  addEventListener('keydown', (e) => { if (e.key === 'Enter' && e.target.type === 'password') save(); }, true);
  addEventListener('click', (e) => {
    const button = e.target.closest?.('button, input[type=submit], [role=button]');
    // A button that sends its form, or says it signs in; not the eye that shows the password.
    if (button && ((button.type === 'submit' && button.form) || /giriş|oturum|kayıt|log ?in|sign ?(in|up)|continue|devam|[iİ]leri|next/i.test(button.textContent + (button.value || '')))) save();
  }, true);

  // As a page's own script would not notice a value set from here, it is set the native way and announced.
  const put = (box, value) => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(box, value);
    for (const kind of ['input', 'change']) box.dispatchEvent(new Event(kind, { bubbles: true }));
  };
  let ours = ''; // what was put in the password box; anything the user typed is left alone
  const fill = async () => {
    const password = boxes().find(shown);
    const free = () => !password.value || password.value === ours;
    if (!password || !free()) return;
    const name = nameBox(password);
    const found = await ask({ k: 'want', user: name?.value ?? '' });
    if (!free()) return;
    if (!found) {
      if (password.value) put(password, ''); // another name was typed: its password is not the one there
      return;
    }
    const saved = JSON.parse(found);
    if (name && !name.value) put(name, saved.user);
    ours = saved.password;
    if (password.value !== ours) put(password, ours);
  };
  // Sign-ins that ask the name first (Google, Microsoft) show its box with no password box yet. Only boxes that
  // say they are for signing in: a newsletter's e-mail box is none of our business.
  const firstStep = () => [...document.querySelectorAll('input[autocomplete~=username], input[name=identifier], input[name=loginfmt]')]
    .find((e) => ['text', 'email', 'tel'].includes(e.type) && shown(e));
  const fillName = async (box) => {
    const found = !box.value && (await ask({ k: 'want', user: '' }));
    if (found && !box.value) put(box, JSON.parse(found).user);
  };
  addEventListener('change', (e) => {
    const password = boxes().find(shown);
    if (password && e.target === nameBox(password)) fill();
  }, true);

  // Sign-in boxes often appear after the page has loaded.
  const seen = new WeakSet();
  const look = () => {
    const password = boxes().find(shown);
    const box = password || firstStep();
    if (box && !seen.has(box)) { seen.add(box); if (password) fill(); else fillName(box); }
  };
  let due = 0;
  new MutationObserver(() => { due ||= setTimeout(() => { due = 0; look(); }, 300); })
    .observe(document.documentElement, { childList: true, subtree: true, attributes: true, attributeFilter: ['style', 'class', 'hidden', 'type'] });
  look();
})();
