// Run by test_visual_report.py with Node Playwright and a local Chromium.
const assert = require('node:assert/strict');
const {pathToFileURL} = require('node:url');
const {chromium} = require('playwright');

function checkLayout() {
  const failures = [];
  if (document.documentElement.scrollWidth > innerWidth) failures.push('page overflow');
  for (const element of document.querySelectorAll('button,th,td,dd,summary,figcaption,.score-badge,.pair,.route')) {
    if (element.clientWidth && element.scrollWidth > element.clientWidth + 1) failures.push(element.textContent);
  }
  for (const card of document.querySelectorAll('.card,main>details')) {
    const css = getComputedStyle(card);
    if (css.borderTopWidth !== '1px' || css.borderTop !== css.borderBottom) failures.push('card border');
  }
  for (const svg of document.querySelectorAll('svg')) {
    if (!svg.getBoundingClientRect().width) continue;
    const {width, height} = svg.viewBox.baseVal;
    const labels = [];
    for (const text of svg.querySelectorAll('text')) {
      const b = text.getBBox();
      if (b.x < 0 || b.y < 0 || b.x + b.width > width || b.y + b.height > height)
        failures.push('clipped ' + text.textContent);
      if (labels.some(a => a.x < b.x+b.width && b.x < a.x+a.width && a.y < b.y+b.height && b.y < a.y+a.height))
        failures.push('overlap ' + text.textContent);
      labels.push(b);
    }
  }
  return failures;
}

async function verify(page) {
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  page.on('dialog', async d => { errors.push(d.message()); await d.dismiss(); });
  page.on('request', r => { if (!r.url().startsWith('file:')) errors.push(r.url()); });
  page.setDefaultTimeout(5000);
  await page.goto(pathToFileURL(process.argv[2]).href);
  assert.equal(await page.locator('.tools button').count(), 4);
  assert.equal(await page.locator('select').count(), 0);
  const english = await page.textContent('main');
  const cards = ['Markdown', 'BBCode'];
  const originals = await Promise.all(cards.map(id => page.textContent('#'+id)));
  for (const zh of [false, true]) {
    if (zh) {
      await page.click('#language');
      assert.equal(await page.textContent('#language'), 'EN');
      await page.reload();
    }
    assert.equal(await page.getAttribute('html','lang'), zh ? 'zh-CN' : 'en');
    assert.equal(await page.textContent('#language'), zh ? 'EN' : '中文');
    const text = await page.textContent('main');
    for (const pair of [
      ['Processor','处理器'], ['Best fit','适用场景'], ['Operating system','操作系统'],
      ['Stability telemetry','稳定性遥测'], ['Pointer chase','指针追逐'], ['CPU health','CPU 健康状态'],
      ['Block measurements','分块测量明细'], ['Regional throughput','各区域吞吐量'],
      ['Mitigations Digest','漏洞缓解摘要哈希'], ['Provider','服务商'],
      ['Noisy','波动较大'], ['UNVERIFIED','未验证'], ['Preflight skip','预检 跳过'],
      ['(capped)','（已达时限）'], ['Base Tier · Mid-Range / Balanced','基础档位 · 中端 / 均衡型'],
      ['invalid data','数据无效'], ['counter reset','计数器已重置'], ['no CPU quota','无 CPU 配额'],
      ['insufficient memory','内存不足'], ['insufficient disk space','磁盘空间不足'],
      ['wall-clock budget reached','已达墙钟时间上限'],
    ]) assert(text.includes(pair[Number(zh)]), pair);
    assert(text.includes('Processor Read <svg onload=alert(1)>'));
    assert(text.includes('Read · Network'));
    const reason = 'Read-only file system: No space left, failed ok';
    const prefix = zh ? '从 native-io_uring 回退至 native-direct-mt' : 'Fallback: native-direct-mt from native-io_uring';
    const disk = page.locator('p[data-ui]').filter({hasText:prefix});
    assert.equal(await disk.locator('span').textContent(), reason);
    assert((await disk.textContent()).endsWith(prefix+' ('+reason+')'));
    assert.equal(await page.locator('.nodes td:nth-child(2)').first().getAttribute('data-label'),
                 zh ? '服务商' : 'Provider');
    for (const theme of ['light', 'dark']) {
      await page.emulateMedia({colorScheme:theme});
      const dark = theme === 'dark';
      // Chromium dispatches matchMedia changes on the next rendering update.
      await page.waitForFunction(value => document.querySelector('#theme').getAttribute('aria-pressed') === value,
                                 String(dark));
      assert.equal(await page.textContent('#theme'),
        zh ? (dark ? '浅色模式' : '深色模式') : (dark ? 'Light mode' : 'Dark mode'));
      for (const width of [320, 375, 768, 1280]) {
        await page.setViewportSize({width,height:890});
        for (const open of [false,true]) {
          await page.evaluate(value => document.querySelectorAll('details').forEach(d => d.open=value), open);
          assert.deepEqual(await page.evaluate(checkLayout), [], JSON.stringify({width,zh,theme,open}));
        }
      }
    }
    await page.evaluate(() => {
      document.querySelector('details').open = false;
      window.addEventListener('beforeprint', () => {
        window.expanded = !document.querySelector('details:not([open])');
      }, {once:true});
    });
    await page.emulateMedia({media:'print'});
    assert.deepEqual(await page.evaluate(checkLayout), []);
    assert((await page.pdf({format:'A4'})).length > 10000);
    assert(await page.evaluate(() => window.expanded && !document.querySelector('details').open));
    await page.emulateMedia({media:'screen',colorScheme:'light'});
    for (const fallback of [false,true]) {
      await page.evaluate(useFallback => {
        Object.defineProperty(navigator, 'clipboard', {configurable:true, value:useFallback ? null :
          {writeText:async text => { window.copied=text; }}});
        document.execCommand = cmd => {
          const e = document.activeElement;
          window.copied = e.value.slice(e.selectionStart,e.selectionEnd);
          return cmd === 'copy';
        };
      }, fallback);
      for (const id of cards) {
        const selector = '[data-copy='+id+']';
        assert.equal(await page.textContent(selector), zh ? '复制 '+id+' 卡片' : 'Copy '+id+' Card');
        await page.evaluate(() => { window.copied=null; });
        await page.click(selector);
        const copied = await page.evaluate(() => window.copied);
        assert.equal(copied, await page.textContent('#'+id));
        assert(copied.includes(zh ? '单核 1850' : 'SC 1850'));
        assert(!copied.includes('Read-only file system'));
        assert(copied.includes(zh ? '告警' : 'WARN'));
        assert(!/alert\(|PRIVATE|delete_token|\/Users\/|onload=/.test(copied));
        assert.equal(await page.textContent('#toast'), id+(zh ? ' 卡片已复制' : ' card copied'));
      }
    }
  }
  await page.click('#language');
  assert.equal(await page.textContent('main'), english);
  assert.deepEqual(await Promise.all(cards.map(id => page.textContent('#'+id))), originals);
  await page.addInitScript(() => Object.defineProperty(window, 'localStorage', {
    get() { throw new DOMException('blocked', 'SecurityError'); }
  }));
  await page.reload();
  assert.equal(await page.textContent('#language'), '中文');
  await page.click('#language');
  await page.click('#theme');
  assert.equal(await page.textContent('#theme'), '浅色模式');
  await page.evaluate(() => {
    Object.defineProperty(navigator,'clipboard',{value:null});
    document.execCommand = () => false;
  });
  await page.click('[data-copy=Markdown]');
  assert.equal(await page.inputValue('#manual'), await page.textContent('#Markdown'));
  assert.match(await page.textContent('#toast'), /手动复制/);
  await page.goto(pathToFileURL(process.argv[3]).href);
  for (const zh of [false, true]) {
    if (zh) await page.click('#language');
    assert.equal(await page.textContent('main>details>p'), zh ? '基础档位 · 中高端' : 'Base Tier · Upper Mid-Range');
    for (const id of cards) {
      assert((await page.textContent('#'+id)).includes(zh ? ' · 1 线程 · ' : ' · 1 thread · '));
    }
  }
  assert.deepEqual(errors, []);
}

(async () => {
  const browser = await chromium.launch();
  try {
    await verify(await browser.newPage({offline:true, colorScheme:'light'}));
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode=1; });
