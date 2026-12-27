const one = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];
const root = document.documentElement;
const reduced = matchMedia('(prefers-reduced-motion: reduce)');
const compact = matchMedia('(max-width: 900px)');
const header = one('header');
const menu = one('#menu');
const theme = one('#theme');
const choices = ['system','light','dark'];
const icons = {system:'system', light:'sun', dark:'moon'};
const systemDark = matchMedia('(prefers-color-scheme: dark)');

function setMenu(open) {
  if (header.classList.contains('open') === open) return;
  header.classList.toggle('open', open);
  menu.setAttribute('aria-expanded', open);
  menu.setAttribute('aria-label', open ? 'Close navigation' : 'Open navigation');
}
menu.onclick = event => {
  const open = !header.classList.contains('open');
  setMenu(open);
  if (open && event.detail === 0) one('nav a').focus({preventScroll:true});
};
document.addEventListener('click', event => {
  if (!menu.contains(event.target)) setMenu(false);
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && header.classList.contains('open')) {
    setMenu(false);
    menu.focus();
  }
});
header.addEventListener('focusout', event => {
  if (!header.contains(event.relatedTarget) && event.relatedTarget) setMenu(false);
});
header.addEventListener('wheel', event => {
  if (header.classList.contains('open') && !event.target.closest('nav')) event.preventDefault();
}, {passive:false});
compact.onchange = () => {
  if (!compact.matches) setMenu(false);
};

function applyTheme(mode) {
  const appearance = mode === 'system' ? (systemDark.matches ? 'dark' : 'light') : mode;
  root.dataset.choice = mode;
  root.dataset.theme = appearance;
  const next = choices[(choices.indexOf(mode) + 1) % choices.length];
  const label = mode[0].toUpperCase() + mode.slice(1);
  one('#theme use').setAttribute('href', '#' + icons[mode]);
  one('#theme .hint').textContent = label;
  theme.setAttribute('aria-label', label + ' theme. Switch to ' + next);
}
function chooseTheme(mode) {
  applyTheme(mode);
  try { localStorage.setItem('facet-theme', mode); } catch {}
}
theme.onclick = () => chooseTheme(choices[(choices.indexOf(root.dataset.choice) + 1) % choices.length]);
systemDark.addEventListener('change', () => {
  if (root.dataset.choice === 'system') applyTheme('system');
});
addEventListener('storage', event => {
  if (event.key === 'facet-theme') applyTheme(choices.includes(event.newValue) ? event.newValue : 'system');
});
addEventListener('pageshow', event => {
  if (!event.persisted) return;
  let mode = root.dataset.choice;
  try { mode = localStorage.getItem('facet-theme'); } catch {}
  applyTheme(choices.includes(mode) ? mode : 'system');
});
applyTheme(root.dataset.choice);

if (one('.method')) {
  const overview = one('nav a');
  function setOverviewLink() {
    overview.href = reduced.matches ? 'index.html#top' : 'index.html#capture';
  }
  reduced.addEventListener('change', setOverviewLink);
  setOverviewLink();
}

const navigation = all('nav a');
const sections = all('main:not(.method) > section');
let activeSection;
let destination;
let sectionStarts = [];

function highlight(section) {
  if (section === activeSection) return;
  activeSection = section;
  navigation.forEach((link, index) => {
    if (section && sections[index] === section) link.setAttribute('aria-current', 'location');
    else link.removeAttribute('aria-current');
  });
}

function updateHeader() {
  header.classList.toggle('scrolled', scrollY > 24);
  if (!sections.length) return;
  const current = sections[sectionStarts.findLastIndex(top => top <= scrollY)];
  if (current === destination) destination = null;
  highlight(destination || current);
}

function resumeTracking() {
  if (!destination) return;
  destination = null;
  updateHeader();
}

if (sections.length) {
  // Measure only when layout changes, including FAQ and demo expansion.
  // Scroll events only compare numbers, even while the model is moving.
  function measureSections() {
    const threshold = Math.max(header.offsetHeight + 1, innerHeight * .35);
    sectionStarts = sections.map(section => section.getBoundingClientRect().top + scrollY - threshold);
    // On tall displays the download section can stop below the threshold.
    const bottom = root.scrollHeight - innerHeight;
    if (bottom > 0) sectionStarts[sections.length - 1] = Math.min(sectionStarts.at(-1), bottom - 1);
    updateHeader();
  }
  const layout = new ResizeObserver(measureSections);
  for (const section of sections) layout.observe(section);
  layout.observe(header);
  addEventListener('resize', measureSections);
  measureSections();

  // Native anchor scrolling owns position and history. Show the requested section
  // immediately instead of highlighting every link along the way.
  document.addEventListener('click', event => {
    if (event.defaultPrevented || event.button || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const link = event.target.closest('a[href^="#"]');
    if (!link || link.target || link.hasAttribute('download')) return;
    const target = document.getElementById(link.hash.slice(1));
    if (!target) return;
    destination = target.id === 'top' ? sections[0] : target.closest('section');
    updateHeader();
  });
  // A second anchor can retarget a scroll without briefly restoring the old link.
  addEventListener('pointerdown', event => {
    if (!event.target.closest('a[href^="#"]')) resumeTracking();
  }, {passive:true});
  for (const type of ['wheel', 'touchmove']) {
    addEventListener(type, resumeTracking, {passive:true});
  }
  addEventListener('keydown', event => {
    if (['ArrowDown','ArrowUp','PageDown','PageUp','Home','End',' '].includes(event.key)) resumeTracking();
  });
  addEventListener('scrollend', resumeTracking);
}
addEventListener('scroll', updateHeader, {passive:true});
updateHeader();

// Keep the first view and touch devices free of the text selection script.
const selectionPointer = matchMedia('(hover:hover) and (pointer:fine) and (forced-colors:none)');
addEventListener('load', () => {
  const later = window.requestIdleCallback || (fn => setTimeout(fn, 0));
  function loadSelection() {
    if (!selectionPointer.matches) {
      selectionPointer.addEventListener('change', loadSelection, {once:true});
      return;
    }
    const script = document.createElement('script');
    script.src = 'selection.js';
    script.fetchPriority = 'low';
    document.head.append(script);
  }
  later(loadSelection);
});
