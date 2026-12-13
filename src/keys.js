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

  // More than one account for the site: their names are listed under the box and the person chooses. The list
  // sits in a closed root, out of reach of the page's styles and scripts.
  let list = null;
  const close = () => { list?.host.remove(); list = null; };
  const offered = new WeakMap(); // box -> the names
  const open = (box) => {
    close();
    if (!offered.has(box) || !shown(box) || box.value || (box.type === 'password' && nameBox(box)?.value)) return;
    const host = document.createElement('div');
    const menu = host.attachShadow({ mode: 'closed' }).appendChild(document.createElement('div'));
    menu.style.cssText = 'position:fixed;z-index:2147483647;max-height:216px;overflow:auto;padding:4px 0;background:#17171a;color:#eee;border:1px solid #38383f;border-radius:8px;box-shadow:0 8px 24px #0008;font:14px/36px system-ui,sans-serif;text-align:left';
    for (const user of offered.get(box)) {
      const row = menu.appendChild(document.createElement('div'));
      row.textContent = user;
      row.style.cssText = 'height:36px;padding:0 14px;cursor:pointer;white-space:nowrap';
      row.onmouseenter = () => { row.style.background = '#2a2a31'; };
      row.onmouseleave = () => { row.style.background = ''; };
      row.onmousedown = (e) => e.preventDefault(); // the box keeps the focus
      row.onclick = () => pick(box, user);
    }
    document.documentElement.append(host);
    list = { host, box };
    // It follows its box: sign-in pages slide them about, and take them away.
    const place = () => {
      if (list?.host !== host) return;
      if (!shown(box)) return close();
      const at = box.getBoundingClientRect();
      Object.assign(menu.style, { left: at.left + 'px', top: at.bottom + 4 + 'px', minWidth: at.width + 'px' });
      requestAnimationFrame(place);
    };
    place();
  };
  const offer = (where, users) => {
    for (const box of where) {
      if (!offered.has(box)) {
        for (const kind of ['focus', 'click']) box.addEventListener(kind, () => open(box));
        box.addEventListener('input', close);
      }
      offered.set(box, users);
    }
    open(where[0]);
  };
  const pick = async (box, user) => {
    close();
    const name = box.type === 'password' ? nameBox(box) : box;
    if (name && shown(name)) return put(name, user); // the change brings the password, where there is a box for it
    const found = await ask({ k: 'want', user });
    if (found && (!box.value || box.value === ours)) put(box, (ours = JSON.parse(found).password));
  };
  addEventListener('mousedown', (e) => { if (list && e.target !== list.host && e.target !== list.box) close(); }, true);
  addEventListener('keydown', (e) => { if (e.key === 'Escape' || e.key === 'Tab') close(); }, true);

  const fill = async () => {
    const password = boxes().find(shown);
    const free = () => !password.value || password.value === ours;
    if (!password || !free()) return;
    const name = nameBox(password);
    const found = await ask({ k: 'want', user: name?.value ?? '' });
    if (!free()) return;
    const saved = found && JSON.parse(found);
    if (!saved || saved.users) {
      if (password.value) put(password, ''); // another name was typed: its password is not the one there
      if (saved) offer(name && shown(name) ? [name, password] : [password], saved.users);
      return;
    }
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
    if (!found || box.value) return;
    const saved = JSON.parse(found);
    if (saved.users) offer([box], saved.users);
    else put(box, saved.user);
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
