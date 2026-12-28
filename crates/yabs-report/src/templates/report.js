(() => {
  const root = document.documentElement;
  const theme = document.getElementById('theme');
  const toast = document.getElementById('toast');
  const fallback = document.getElementById('manual');
  const system = matchMedia('(prefers-color-scheme: dark)');
  const key = 'yabs-ng:theme';
  const language = document.getElementById('language');
  const langKey = 'yabs-ng:language';
  let zh = false;
  let timer;
  // Only fixed labels and the numeric, allowlisted cards. Never walk arbitrary
  // report text (models, providers, diagnostics, etc.) or parse it as HTML.
  const labels = new Map(document.getElementById('zh').textContent.trim().split('\n').map(s => s.split('|')));
  const keys = [...labels.keys()].sort((a,b) => b.length - a.length)
    .map(s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
  const terms = new RegExp('(^|\\W)(' + keys.join('|') + ')(?!\\w)', 'g');
  const translations = [];
  function remember(node) {
    const en = node.nodeValue;
    const cn = en.replace(terms, (_, prefix, key) => prefix + labels.get(key));
    if (cn !== en) translations.push([node, en, cn]);
  }
  for (const el of document.querySelectorAll(
    'head title,.brand span,[data-copy],.meta span,.advice strong,.warn-list strong,.score-badge,' +
    'dt,h2,.kpi-label,.kpi-detail,.legend>*,figcaption,' +
    '.telemetry small,.band strong,.steps div,.steps small,.route small,.route strong,svg text,' +
    '.latency td,.nodes td.num,.nodes td:last-child,[data-values] td,' +
    'summary,th,main>details>p,.radar p,.plots p,section>strong,[data-ui],footer,pre'
  )) {
    for (const child of el.childNodes) if (child.nodeType === 3) remember(child);
  }
  for (const el of document.querySelectorAll('[aria-label]')) remember(el.getAttributeNode('aria-label'));
  function localize() {
    root.lang = zh ? 'zh-CN' : 'en';
    language.lang = zh ? 'en' : 'zh-CN';
    language.textContent = zh ? 'EN' : '中文';
    for (const [node, en, cn] of translations) node.nodeValue = zh ? cn : en;
    stackTables();
    fallback.hidden = true;
    toast.textContent = '';
    sync();
  }
  language.onclick = () => {
    zh = !zh;
    localize();
    try { localStorage.setItem(langKey, root.lang); } catch {}
  };
  function sync() {
    const dark = root.dataset.theme ? root.dataset.theme === 'dark' : system.matches;
    theme.textContent = zh ? (dark ? '浅色模式' : '深色模式') : (dark ? 'Light mode' : 'Dark mode');
    theme.setAttribute('aria-pressed', String(dark));
  }
  try {
    zh = localStorage.getItem(langKey) === 'zh-CN';
    const saved = localStorage.getItem(key);
    if (saved === 'light' || saved === 'dark') root.dataset.theme = saved;
  } catch {}
  localize();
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
          return notice(zh ? '请手动复制选中的卡片。' : 'Copy the selected card manually.');
        }
        fallback.hidden = true;
        button.focus({ preventScroll: true });
      }
      notice(button.dataset.copy + (zh ? ' 卡片已复制' : ' card copied'));
    };
  }
  function stackTables() {
    for (const table of document.querySelectorAll('table')) {
      const headings = table.tHead?.rows[0].cells;
      if (!headings) continue;
      for (const row of table.tBodies[0].rows) {
        for (const cell of row.cells) cell.dataset.label = headings[cell.cellIndex].textContent;
      }
      table.classList.add('stack');
    }
  }
  root.classList.add('interactive');
})();
