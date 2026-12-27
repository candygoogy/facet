// The browser owns the range. As on candygoogy.dev, measure just its text
// nodes: a range across a link or table also reports the boxes of whole elements.
(() => {
  const native = 'input,textarea,select,[contenteditable],dialog,.player,[data-own-selection]';
  const element = node => node instanceof Element ? node : node?.parentElement;
  const appear = {duration:167, easing:'cubic-bezier(0,0,0,1)'};
  const layers = new Map();
  let observer, frame, clearing, clipHeader;
  let clicks, touch, grow, previous;

  function measure(range) {
    const lines = [];
    const part = document.createRange();
    const walker = document.createTreeWalker(element(range.commonAncestorContainer) || document.body, NodeFilter.SHOW_TEXT);
    const clips = new Map();
    clipHeader = range.intersectsNode(header);
    const headerBottom = clipHeader ? header.getBoundingClientRect().bottom : -Infinity;

    // A folded answer or a word in a scrolling panel can have a perfectly
    // good text rectangle even where the letters aren't visible.
    function visible(el) {
      if (el === document.body) return {left:-Infinity, top:-Infinity, right:Infinity, bottom:Infinity};
      if (!el) return null;
      if (clips.has(el)) return clips.get(el);
      let box = visible(el.parentElement);
      const style = getComputedStyle(el);
      if (style.userSelect === 'none' || style.opacity === '0' || el.inert || el.matches(native)) box = null;
      if (box && (style.overflowX !== 'visible' || style.overflowY !== 'visible')) {
        const rect = el.getBoundingClientRect();
        box = {left:Math.max(box.left, rect.left), right:Math.min(box.right, rect.right),
          top:Math.max(box.top, rect.top), bottom:Math.min(box.bottom, rect.bottom)};
      }
      clips.set(el, box);
      return box;
    }

    while (walker.nextNode()) {
      const text = walker.currentNode;
      if (!range.intersectsNode(text)) continue;
      const from = text === range.startContainer ? range.startOffset : 0;
      let to = text === range.endContainer ? range.endOffset : text.length;
      const selected = text.data.slice(from, to);
      if (!selected.trim()) continue;
      // A Windows double click includes the next space. Keep it in the copy.
      if (clicks === 2) to = from + selected.trimEnd().length;
      const el = text.parentElement;
      if (el.closest('details:not([open])') && !el.closest('summary')) continue;
      const clip = visible(el);
      if (!clip) continue;
      const style = getComputedStyle(el);
      if (style.visibility !== 'visible') continue;
      const size = parseFloat(style.fontSize);
      const spacing = parseFloat(style.lineHeight);
      const cell = el.closest('th,td');
      const host = el.closest('header,.stage') || document.body;
      const inverse = !!el.closest('.btn,.metric [aria-pressed=true]') ||
        (root.dataset.theme !== 'dark' && !!el.closest('.example .caption'));
      // Room for the round ends beside the first and last letter.
      const pad = Math.min(14, Math.max(5, size * .28));
      part.setStart(text, from);
      part.setEnd(text, to);
      for (const rect of part.getClientRects()) {
        if (rect.width < 1) continue;
        // Manrope's ascent and descent overlap on tight headings. Centre the
        // band on the type and reserve two pixels between line boxes.
        const height = Number.isFinite(spacing) ? Math.min(rect.height, spacing - 2) : rect.height;
        const mid = (rect.top + rect.bottom) / 2;
        const top = Math.max(mid - height / 2, clip.top, host === header ? -Infinity : headerBottom);
        const bottom = Math.min(mid + height / 2, clip.bottom);
        const left = Math.max(rect.left - pad, clip.left);
        const right = Math.min(rect.right + pad, clip.right);
        if (right <= left || bottom <= top) continue;
        const line = lines.findLast(l => l.host === host && l.cell === cell && l.inverse === inverse && Math.abs(mid - l.mid) < height / 2
          && Math.max(left - l.right, l.left - right) < size);
        if (line) {
          line.left = Math.min(left, line.left);
          line.right = Math.max(right, line.right);
          line.top = Math.min(top, line.top);
          line.bottom = Math.max(bottom, line.bottom);
        } else {
          lines.push({left, right, top, bottom, mid, cell, host, inverse});
          // Leave exceptionally long ranges to the browser.
          if (lines.length > 120) return null;
        }
      }
    }
    // Each layer travels with the text, including the sticky intro and the
    // fixed header. Read all origins before writing any of the marks.
    const origins = new Map();
    for (const line of lines) {
      if (!origins.has(line.host)) origins.set(line.host, line.host.getBoundingClientRect());
      const origin = origins.get(line.host);
      line.left -= origin.left;
      line.right -= origin.left;
      line.top -= origin.top;
      line.bottom -= origin.top;
      line.mid -= origin.top;
    }
    return lines;
  }

  // A third click expands out from the selected word. Start the other lines
  // at the point directly above or below it, even on a short final line.
  function expand(mark, line, word) {
    // Grow the width itself: scaling would squash the round ends.
    const width = line.right - line.left;
    let start = 0, left = (line.left + line.right) / 2;
    if (word) {
      const here = word.mid >= line.top && word.mid <= line.bottom;
      start = here ? word.right - word.left : 0;
      left = here ? word.left : (word.left + word.right) / 2;
      if (start >= width) return;
      left = Math.max(line.left, Math.min(left, line.right - start));
    }
    mark.animate([{width:start + 'px', translate:left + 'px ' + line.top + 'px'},
      {width:width + 'px', translate:line.left + 'px ' + line.top + 'px'}], appear);
  }

  function clear() {
    if (!layers.size) return;
    clearTimeout(clearing);
    clearing = previous = undefined;
    for (const layer of layers.values()) layer.remove();
    layers.clear();
    root.classList.remove('framed');
    observer.disconnect();
    document.removeEventListener('scroll', onScroll, true);
    removeEventListener('resize', follow);
    document.removeEventListener('toggle', follow, true);
    document.removeEventListener('transitionend', follow);
  }

  function draw() {
    frame = 0;
    const selection = getSelection();
    if (!selectionPointer.matches || touch || selection?.rangeCount > 1 ||
        element(selection?.anchorNode)?.closest(native) || element(selection?.focusNode)?.closest(native)) {
      return clear();
    }
    if (!selection?.rangeCount || selection.isCollapsed) {
      if (!layers.size || clearing) return;
      root.classList.remove('framed');
      if (reduced.matches) return clear();
      for (const layer of layers.values()) layer.classList.add('clearing');
      clearing = setTimeout(clear, 120);
      return;
    }
    const lines = measure(selection.getRangeAt(0));
    if (!lines || (!lines.length && !layers.size)) return clear();
    if (!layers.size) {
      observer ??= new ResizeObserver(follow);
      observer.observe(document.body);
      document.addEventListener('scroll', onScroll, {capture:true, passive:true});
      addEventListener('resize', follow);
      document.addEventListener('toggle', follow, true);
      document.addEventListener('transitionend', follow);
    }
    clearTimeout(clearing);
    clearing = undefined;
    // Keep following a range scrolled entirely out of a panel, so the marks
    // return when the text does, without a new selectionchange.
    root.classList.toggle('framed', !!lines.length);
    const word = grow && previous;
    for (const layer of layers.values()) {
      layer.classList.remove('clearing');
      if (word) layer.getAnimations({subtree:true}).forEach(animation => animation.cancel());
    }
    grow = false;
    previous = lines.length === 1 ? lines[0] : null;
    const used = new Map();
    for (const line of lines) {
      let layer = layers.get(line.host);
      if (!layer) {
        layer = document.createElement('div');
        layer.className = 'selection';
        layer.setAttribute('aria-hidden', 'true');
        line.host.append(layer);
        layers.set(line.host, layer);
      }
      const i = used.get(layer) || 0;
      used.set(layer, i + 1);
      let mark = layer.children[i];
      const fresh = !mark;
      if (!mark) {
        mark = document.createElement('span');
        layer.append(mark);
      }
      mark.classList.toggle('inverse', line.inverse);
      mark.style.width = line.right - line.left + 'px';
      const height = line.bottom - line.top;
      mark.style.height = height + 'px';
      mark.style.borderRadius = height * .3 + 'px';
      mark.style.translate = line.left + 'px ' + line.top + 'px';
      // Select All paints at once. A drag tracks both edges from its first frame.
      if (reduced.matches || lines.length > 12) continue;
      if (word || (fresh && clicks === 2)) expand(mark, line, word);
      else if (fresh) mark.animate([{scale:'1 .75'}, {scale:'1 1'}], appear);
    }
    for (const layer of layers.values()) {
      while (layer.childElementCount > (used.get(layer) || 0)) layer.lastChild.remove();
    }
  }

  function schedule() {
    if (!frame) frame = requestAnimationFrame(draw);
  }
  function follow() {
    if (layers.size && !clearing) schedule();
  }
  function onScroll(event) {
    // Only nested panels and a range crossing the header need new clipping.
    if (event.target !== document || clipHeader) follow();
  }
  document.addEventListener('pointerdown', event => {
    touch = event.pointerType !== 'mouse';
    if (touch || clearing) clear();
  }, true);
  // A pending resize can draw the new range before selectionchange arrives.
  // Remember the click count before the browser updates the range.
  document.addEventListener('mousedown', event => {
    clicks = event.detail;
    grow = clicks === 3;
  }, true);
  document.addEventListener('keydown', () => { clicks = 0; grow = touch = false; }, true);
  document.addEventListener('selectionchange', () => {
    if (layers.size || !getSelection()?.isCollapsed) schedule();
  });
  selectionPointer.addEventListener('change', schedule);
  reduced.addEventListener('change', () => {
    if (reduced.matches) {
      for (const layer of layers.values()) layer.getAnimations({subtree:true}).forEach(animation => animation.finish());
    }
    follow();
  });
  if (!getSelection()?.isCollapsed) schedule();
})();
