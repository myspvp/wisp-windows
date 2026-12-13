// A YouTube video opens at the minute it was left at. Kept by YouTube's own site storage on this computer.
if (location.hostname.endsWith('youtube.com')) {
  let shown; // the video whose saved place was already looked up
  addEventListener('emptied', () => { shown = null; }, true);
  addEventListener('timeupdate', e => {
    const v = e.target, player = v.closest?.('#movie_player:not(.ad-showing)');
    // The player's own answer, not the address: the address changes before the video does.
    const data = player?.getVideoData?.();
    if (!data?.video_id || data.isLive || !(v.duration > 60)) return;
    const key = 'wispAt:' + data.video_id;
    if (shown !== data.video_id) {
      shown = data.video_id;
      const at = Number(localStorage.getItem(key));
      if (at > v.currentTime + 5 && !/[?&#]t=/.test(location.href)) v.currentTime = at; // a link with a time wins
    } else if (v.currentTime > v.duration - 15) localStorage.removeItem(key); // watched to the end
    else if (v.currentTime > 5) localStorage.setItem(key, Math.floor(v.currentTime));
  }, true);
}
