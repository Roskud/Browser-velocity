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
    const found = [];
    const seen = new Set();
    const budget = { left: 2000 };
    const collect = (root) => {
      if (!root || seen.has(root) || budget.left <= 0) return;
      seen.add(root);
      for (const video of root.querySelectorAll("video")) found.push(video);
      const doc = root.ownerDocument || root;
      const walker = doc.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
      for (let node = walker.nextNode(); node && budget.left > 0; node = walker.nextNode()) {
        budget.left -= 1;
        if (node.shadowRoot) collect(node.shadowRoot);
        if (node.localName === "iframe" || node.localName === "frame") {
          try {
            if (node.contentDocument) collect(node.contentDocument);
          } catch (_) {}
        }
      }
    };
    collect(document);
    for (const root of seen) {
      if (root.pictureInPictureElement) {
        const ownerDoc = root.ownerDocument || root;
        if (typeof ownerDoc.exitPictureInPicture === "function") {
          await ownerDoc.exitPictureInPicture();
          return "closed";
        }
      }
    }
    const videos = found.filter((video) => video.readyState > 0 || video.currentSrc);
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
