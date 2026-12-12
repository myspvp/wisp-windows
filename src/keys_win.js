// Windows: gives keys.js the channel it has on the Mac. Unlike there, the page shares this script's world; the
// program takes the site from the engine, so a page can at most ask for its own password.
addEventListener('DOMContentLoaded', () => {
  const channel = window.chrome?.webview;
  if (!channel) return;
  const waiting = new Map();
  let last = 0;
  channel.addEventListener('message', (e) => {
    const answer = JSON.parse(e.data);
    waiting.get(answer.id)?.(answer.found);
    waiting.delete(answer.id);
  });
  const webkit = { messageHandlers: { wispKeys: { postMessage: (text) => new Promise((done) => {
    waiting.set(++last, done);
    channel.postMessage(JSON.stringify({ wispKeys: last, text }));
  }) } } };
  /*KEYS*/
});
