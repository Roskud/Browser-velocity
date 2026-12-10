// Picture in picture: the video of the page in a floating window of its own
// (the engine's). The browser runs this as a user's action (DevTools'
// Runtime.evaluate with a user gesture), so the page needs no click. Run
// again, it closes the window. Answers "opened", "closed", "none" (no
// video), "refused" (the page forbids it for its video) or "failed".
(async () => {
  try {
    if (document.pictureInPictureElement) {
      await document.exitPictureInPicture();
      return "closed";
    }
    if (!document.pictureInPictureEnabled) return "failed";
    const visible = (video) => {
      const box = video.getBoundingClientRect();
      return box.width > 0 && box.height > 0 ? box.width * box.height : 0;
    };
    const videos = Array.from(document.querySelectorAll("video")).filter((video) => video.readyState > 0 || video.currentSrc);
    if (!videos.length) return "none";
    // The one playing, else the largest one shown.
    const playing = videos.filter((video) => !video.paused && !video.ended);
    const pool = playing.length ? playing : videos;
    const video = pool.sort((a, b) => visible(b) - visible(a))[0];
    if (video.disablePictureInPicture) return "refused";
    await video.requestPictureInPicture();
    return "opened";
  } catch (e) {
    return "failed";
  }
})()
