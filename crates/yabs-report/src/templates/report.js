(() => {
  const root = document.documentElement;
  const theme = document.getElementById('theme');
  const toast = document.getElementById('toast');
  const fallback = document.getElementById('manual');
  const system = matchMedia('(prefers-color-scheme: dark)');
  const key = 'yabs-ng:theme';
  let timer;
  function sync() {
    const dark = root.dataset.theme ? root.dataset.theme === 'dark' : system.matches;
    theme.textContent = dark ? 'Light mode' : 'Dark mode';
    theme.setAttribute('aria-pressed', String(dark));
  }
  try {
    const saved = localStorage.getItem(key);
    if (saved === 'light' || saved === 'dark') root.dataset.theme = saved;
  } catch {}
  sync();
  system.addEventListener?.('change', sync);
  theme.onclick = () => {
    root.dataset.theme = theme.getAttribute('aria-pressed') === 'true' ? 'light' : 'dark';
    sync();
    try { localStorage.setItem(key, root.dataset.theme); } catch {}
  };
  function notice(message) {
    clearTimeout(timer);
    toast.textContent = message;
    timer = setTimeout(() => { toast.textContent = ''; }, 2600);
  }
  // Expand audit evidence for printing and restore the reader's own choices.
  let closed;
  window.addEventListener('beforeprint', () => {
    closed ??= document.querySelectorAll('details:not([open])');
    for (const detail of closed) detail.open = true;
  });
  window.addEventListener('afterprint', () => {
    for (const detail of closed ?? []) detail.open = false;
    closed = null;
  });
  for (const button of document.querySelectorAll('[data-copy]')) {
    button.onclick = async () => {
      const value = document.getElementById(button.dataset.copy).textContent;
      fallback.hidden = true;
      try {
        await navigator.clipboard.writeText(value);
      } catch {
        fallback.value = value;
        fallback.hidden = false;
        fallback.focus({ preventScroll: true });
        fallback.select();
        fallback.setSelectionRange(0, value.length);
        let copied = false;
        try { copied = document.execCommand('copy'); } catch {}
        if (!copied) {
          fallback.scrollIntoView({ block: 'nearest' });
          return notice('Copy the selected card manually.');
        }
        fallback.hidden = true;
        button.focus({ preventScroll: true });
      }
      notice(button.dataset.copy + ' card copied');
    };
  }
  for (const table of document.querySelectorAll('table')) {
    const headings = table.tHead?.rows[0].cells;
    if (!headings) continue;
    for (const row of table.tBodies[0].rows) {
      for (const cell of row.cells) cell.dataset.label = headings[cell.cellIndex].textContent;
    }
    table.classList.add('stack');
  }
  root.classList.add('interactive');
})();
