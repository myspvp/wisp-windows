// Per-tab volume, in every frame of a page. Media keep the level the site asked for; what is heard is that
// level times the tab's. The program calls __weakVolume(0..100) on the top frame, which passes it down.
(() => {
  let percent = 100;
  const factor = () => percent / 100;

  // <video> and <audio>
  const volume = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'volume');
  const asked = new WeakMap(); // element -> level the site set
  const routed = new WeakSet(); // elements fed into Web Audio: scaled there, not twice
  const known = new Set(); // WeakRefs, to reach elements outside the document
  const apply = (m) => {
    if (!asked.has(m)) { asked.set(m, volume.get.call(m)); known.add(new WeakRef(m)); }
    volume.set.call(m, asked.get(m) * (routed.has(m) ? 1 : factor()));
  };
  Object.defineProperty(HTMLMediaElement.prototype, 'volume', {
    configurable: true,
    enumerable: true,
    get() { return asked.has(this) ? asked.get(this) : volume.get.call(this); },
    set(v) {
      const level = Number(v);
      if (!(level >= 0 && level <= 1)) return volume.set.call(this, v); // throws as usual
      if (!asked.has(this)) known.add(new WeakRef(this));
      asked.set(this, level);
      apply(this);
    },
  });
  const play = HTMLMediaElement.prototype.play;
  HTMLMediaElement.prototype.play = function () { apply(this); return play.apply(this, arguments); };
  addEventListener('play', (e) => { if (e.target instanceof HTMLMediaElement) apply(e.target); }, true);

  // Web Audio: whatever goes to the speakers passes through one gain per context.
  const gains = new WeakMap(); // context -> gain node
  const contexts = new Set(); // WeakRefs of those gain nodes
  if (window.AudioNode) {
    const connect = AudioNode.prototype.connect, disconnect = AudioNode.prototype.disconnect;
    const gainFor = (context) => {
      let gain = gains.get(context);
      if (!gain) {
        gain = context.createGain();
        gain.gain.value = factor();
        connect.call(gain, context.destination);
        gains.set(context, gain);
        contexts.add(new WeakRef(gain));
      }
      return gain;
    };
    AudioNode.prototype.connect = function (to, ...rest) {
      if (to !== this.context.destination) return connect.call(this, to, ...rest);
      connect.call(this, gainFor(this.context), ...rest);
      return to;
    };
    AudioNode.prototype.disconnect = function (...args) {
      if (args[0] === this.context.destination && gains.has(this.context)) args[0] = gains.get(this.context);
      return disconnect.apply(this, args);
    };
    for (const Context of [window.AudioContext, window.webkitAudioContext]) {
      const source = Context && Context.prototype.createMediaElementSource;
      if (source) Context.prototype.createMediaElementSource = function (m) { routed.add(m); apply(m); return source.call(this, m); };
    }
  }

  const passDown = () => { for (let i = 0; i < frames.length; i++) frames[i].postMessage({ weakVolume: percent }, '*'); };
  const set = (value) => {
    percent = value;
    for (const ref of known) { const m = ref.deref(); if (m) apply(m); else known.delete(ref); }
    for (const m of document.querySelectorAll('video, audio')) apply(m);
    for (const ref of contexts) { const gain = ref.deref(); if (gain) gain.gain.value = factor(); else contexts.delete(ref); }
    passDown();
  };
  Object.defineProperty(window, '__weakVolume', { value: set });
  addEventListener('message', (e) => {
    if (e.source === parent && parent !== window && typeof e.data?.weakVolume === 'number') set(e.data.weakVolume);
    else if (e.data === 'weak-volume?' && percent !== 100) e.source?.postMessage({ weakVolume: percent }, '*');
  });
  if (parent !== window) parent.postMessage('weak-volume?', '*'); // a frame added after the level was set

  // The wheel over a video scrolls the page: players that change the volume with it never hear of it.
  // A muted loop is a page background, left alone.
  addEventListener('wheel', (e) => {
    if (e.ctrlKey) return;
    const over = [...document.getElementsByTagName('video')].some((v) => {
      const r = v.getBoundingClientRect();
      return !(v.muted && v.loop) && e.clientX >= r.left && e.clientX < r.right && e.clientY >= r.top && e.clientY < r.bottom;
    });
    if (over) e.stopImmediatePropagation();
  }, { capture: true, passive: true });
})();
