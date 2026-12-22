function control(button, symbol, label) {
  button.querySelector('use').setAttribute('href', '#' + symbol);
  button.setAttribute('aria-label', label);
  button.title = label;
}

const video = one('video');
const reel = one('.reel');
const movie = one('.movie');
const seek = one('.transport input');
const clock = one('.time');
const seekHint = one('.seek-hint');
const expand = one('.expand');
const theater = one('dialog');
const player = one('.player');
const demos = all('[data-demo]');
const format = video.canPlayType('video/mp4; codecs="avc1.42E01E"') ? 'mp4' : 'webm';
let visible = false, autoPlay = !reduced.matches;
let currentDemo = demos[0];

function asset(path) { return path; }

// Where the player is small, a 1280 px copy of the demo looks the same. The full file takes
// over at the same moment when the player is enlarged or the window grows. If it fails, the
// copy plays on.
let fullSize, fullFailed, resumeAt = 0;

// The place in the demo from 0 to 1. While a file is on its way, the place to start it from.
function position() {
  return video.readyState ? video.currentTime / video.duration : resumeAt;
}

function moveTo(place) {
  resumeAt = video.readyState ? 0 : place;
  if (video.readyState) video.currentTime = place * video.duration;
}

function openDemo(full, place) {
  fullSize = full;
  resumeAt = place;
  video.dataset.loaded = currentDemo.dataset.demo;
  video.preload = 'metadata';
  video.src = asset('media/' + currentDemo.dataset.demo + (full ? '.' : '-720.') + format);
}

function loadDemo() {
  const loaded = video.dataset.loaded === currentDemo.dataset.demo;
  const full = !fullFailed && (theater.open || video.clientWidth * devicePixelRatio > 1280);
  if (loaded && (fullSize || !full)) return;
  if (loaded) coverVideo(true);
  openDemo(full, loaded ? position() : 0);
}

function resizeDemo() {
  if (video.dataset.loaded) loadDemo();
  syncPlayback();
}
new ResizeObserver(resizeDemo).observe(video);

video.onloadedmetadata = () => {
  if (resumeAt) video.currentTime = resumeAt * video.duration;
  resumeAt = 0;
};

function startVideo() {
  loadDemo();
  video.play().catch(error => {
    if (error.name !== 'AbortError' && video.paused) {
      control(movie, 'play', 'Play demonstration');
      showPoster();
    }
  });
}

function syncPlayback() {
  if (autoPlay && (visible || theater.open) && !document.hidden) startVideo();
  else video.pause();
}

function stamp(seconds) {
  return '0:' + String(Math.floor(seconds)).padStart(2, '0');
}

function progress() {
  if (!Number.isFinite(video.duration) || !video.duration || resumeAt) return;
  const played = Math.round(video.currentTime / video.duration * seek.max);
  if (played !== seek.valueAsNumber) {
    seek.value = played;
    seek.style.setProperty('--played', played / 10 + '%');
  }
  const time = stamp(video.currentTime) + ' / ' + stamp(video.duration);
  if (clock.textContent !== time) {
    clock.textContent = time;
    seek.setAttribute('aria-valuetext', time);
  }
}

one('.replay').onclick = () => {
  loadDemo();
  moveTo(0);
  autoPlay = true;
  syncPlayback();
};

seek.onpointermove = event => {
  if (event.pointerType === 'touch' || !Number.isFinite(video.duration)) return;
  const {left, width} = seek.getBoundingClientRect();
  const fraction = Math.min(1, Math.max(0, (event.clientX - left) / width));
  seekHint.style.left = fraction * 100 + '%';
  seekHint.textContent = stamp(video.duration * fraction);
};
seek.onpointerleave = seek.onpointercancel = () => {
  seekHint.textContent = '';
};
seek.oninput = () => {
  seek.style.setProperty('--played', seek.value / 10 + '%');
  if (video.dataset.loaded) moveTo(seek.value / seek.max);
};
video.ontimeupdate = video.ondurationchange = progress;
let frame;
function followPlayback() {
  progress();
  if (!video.paused && !reduced.matches) frame = requestAnimationFrame(followPlayback);
}
video.onplaying = () => {
  cancelAnimationFrame(frame);
  followPlayback();
};
video.onclick = movie.onclick = () => {
  autoPlay = video.paused;
  syncPlayback();
};
video.onplay = () => control(movie, 'pause', 'Pause demonstration');
video.onpause = () => {
  if (video.paused) control(movie, 'play', 'Play demonstration');
};

// Keep one snapshot over the decoder. If interrupted, start from the
// composite the visitor actually sees, including the unfinished fade.
let cover, fade;
function clearCover() {
  fade?.cancel();
  cover?.remove();
  cover = fade = null;
}

function coverVideo(sameDemo) {
  if ((reduced.matches && !sameDemo) || video.readyState < 2 || (cover && !fade)) return;
  const snapshot = document.createElement('canvas');
  snapshot.className = 'frame';
  snapshot.width = Math.min(video.videoWidth, video.clientWidth * devicePixelRatio);
  snapshot.height = Math.round(snapshot.width * video.videoHeight / video.videoWidth);
  const ctx = snapshot.getContext('2d', {alpha:false});
  if (!ctx) return;
  ctx.drawImage(video, 0, 0, snapshot.width, snapshot.height);
  if (cover) {
    ctx.globalAlpha = Number(getComputedStyle(cover).opacity);
    ctx.drawImage(cover, 0, 0, snapshot.width, snapshot.height);
    clearCover();
  }
  cover = snapshot;
  video.after(cover);
}

function revealDemo() {
  if (!cover || fade) return;
  if (reduced.matches) return clearCover();
  fade = cover.animate([{opacity:1},{opacity:0}], {
    duration:340, easing:'cubic-bezier(.36,0,.2,1)', fill:'forwards'
  });
  fade.onfinish = event => {
    if (event.target === fade) clearCover();
  };
}

// A paused player can show its poster without decoding a video frame.
function showPoster() {
  if (!cover || fade) return;
  const poster = new Image();
  poster.src = video.poster;
  const done = () => {
    if (poster.src === video.poster && (video.paused || video.error)) revealDemo();
  };
  poster.decode().then(done, done);
}

video.onloadeddata = video.onseeked = () => requestAnimationFrame(() => {
  if (video.readyState >= 2 && !video.seeking) revealDemo();
});
video.onerror = () => {
  if (fullSize) {
    fullFailed = true;
    openDemo(false, position());
    syncPlayback();
    return;
  }
  // Nothing to play: back to the poster, as before the first Play. The next one asks again.
  autoPlay = fullFailed = false;
  delete video.dataset.loaded;
  video.removeAttribute('src');
  video.load();
  control(movie, 'play', 'Play demonstration');
  seek.value = 0;
  seek.style.setProperty('--played', '0%');
  clock.textContent = '';
  seek.removeAttribute('aria-valuetext');
  showPoster();
};

for (const button of demos) {
  button.onclick = () => {
    if (currentDemo === button) return;
    coverVideo();
    currentDemo = button;
    fullFailed = false;
    for (const other of demos) other.setAttribute('aria-pressed', other === button);
    video.poster = asset('media/' + button.dataset.demo + '.webp');
    video.setAttribute('aria-label', button.querySelector('span').textContent);
    video.setAttribute('aria-describedby', button.getAttribute('aria-describedby'));
    seekHint.textContent = '';
    loadDemo();
    syncPlayback();
    if (video.paused) showPoster();
  };
}

expand.onclick = () => {
  if (theater.open) return theater.close();
  theater.append(reel);
  expand.setAttribute('aria-label', 'Close enlarged demonstration');
  theater.showModal();
  fullFailed = false;
  expand.focus({preventScroll:true});
  resizeDemo();
};
theater.onclick = event => {
  if (event.target === theater) theater.close();
};
theater.onclose = () => {
  player.append(reel);
  expand.setAttribute('aria-label', 'Enlarge demonstration');
  expand.focus({preventScroll:true});
  syncPlayback();
};
new IntersectionObserver(entries => {
  // Reflow can move the player out and back in during one observer batch.
  visible = entries.at(-1).isIntersecting;
  if (visible && !reduced.matches) loadDemo();
  syncPlayback();
}).observe(player);
document.addEventListener('visibilitychange', syncPlayback);

function motion() {
  root.classList.toggle('motion', !reduced.matches);
  const first = one('nav a');
  first.href = reduced.matches ? '#top' : '#capture';
  first.textContent = reduced.matches ? 'Overview' : 'How it works';
  if (reduced.matches) {
    clearCover();
    autoPlay = false;
    video.pause();
  }
}
reduced.onchange = motion;
motion();

// Median times in milliseconds. Each pair is [warm, after 15 seconds idle].
const timings = JSON.parse(one('#timing-data').textContent);
const metrics = all('.metric button');
const idle = one('.settings input');
const tracks = all('.track i');
const readings = all('.reading strong');
const narrative = one('#speed .intro p');
let metric = 0;

function compare() {
  const {caption,limit,values} = timings[metric];
  const condition = idle.checked ? 'After a 15-second pause' : 'In warm runs';
  const action = metric ? 'the image reached the clipboard' : 'the capture screen appeared';
  const times = values.map(pair => pair[Number(idle.checked)] + ' ms');
  narrative.replaceChildren(condition + ', ' + action + ' in ');
  times.forEach((time,i) => {
    const number = document.createElement('strong');
    number.textContent = time;
    narrative.append(number, i ? ' with Snipping Tool.' : ' with Facet and ');
  });
  one('.results p').textContent = caption;
  one('.axis').replaceChildren(...Array.from({length:5}, (_, i) => {
    const tick = document.createElement('span');
    tick.textContent = limit * i / 4 + (i === 4 ? ' ms' : '');
    return tick;
  }));
  tracks.forEach((line, i) => {
    for (const animation of line.getAnimations()) {
      if (animation.id === 'enter-bars') animation.cancel();
    }
    readings[i].textContent = times[i];
    line.style.transform = 'scaleX(' + values[i][Number(idle.checked)]/limit + ')';
  });
}
metrics.forEach((button, index) => {
  button.onclick = () => {
    if (index === metric) return;
    metric = index;
    metrics.forEach(other => other.setAttribute('aria-pressed', button === other));
    compare();
  };
});
idle.onchange = compare;
compare();

// Only one answer can be open. Measure the paragraphs in a single grid cell
// at the real column width, using the bottom padding for the space they need.
const faq = one('#faq');
const questions = one('.questions');
const summaries = all('.questions summary');
function sizeQuestions() {
  const sample = document.createElement('div');
  sample.className = 'answer-measure';
  sample.inert = true;
  sample.append(...all('.questions details p').map(p => p.cloneNode(true)));
  questions.append(sample);
  const answer = Math.ceil(sample.getBoundingClientRect().height);
  const rows = summaries.reduce((height, el) => height + el.getBoundingClientRect().height, 1);
  sample.remove();
  faq.style.setProperty('--answer', answer + 'px');
  faq.style.setProperty('--rows', Math.ceil(rows) + 'px');
}
// Opening a panel changes the list height but leaves the summary sizes alone.
const questionSizes = new ResizeObserver(sizeQuestions);
summaries.forEach(summary => questionSizes.observe(summary));
document.fonts.ready.then(sizeQuestions);

const reveal = new IntersectionObserver(entries => {
  for (const {target, isIntersecting} of entries) {
    if (!isIntersecting) continue;
    reveal.unobserve(target);
    if (reduced.matches) continue;
    if (target.matches('.results')) {
      for (const line of tracks) {
        const animation = line.animate([{transform:'scaleX(0)'},{transform:line.style.transform}],
          {duration:520, easing:'ease-out'});
        animation.id = 'enter-bars';
      }
      continue;
    }
    const distance = target.matches('.key') ? -16 : 10;
    target.animate([{opacity:.7,transform:'translateY(' + distance + 'px)'},{opacity:1,transform:'none'}],
      {duration:420,easing:'ease-out'});
  }
}, {threshold:.1});
all('.showcase,.results,.key').forEach(element => reveal.observe(element));
