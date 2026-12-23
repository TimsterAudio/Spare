// Prints docs/manual/index.html to a PDF, filling in the contents page.
// node docs/manual-pdf.cjs out.pdf   (needs Playwright and pdftotext)
const { chromium } = require('playwright');
const { execFileSync } = require('child_process');
const path = require('path');
(async () => {
  const out = process.argv[2] || 'spare-user-manual.pdf';
  const b = await chromium.launch();
  const p = await b.newPage();
  await p.goto('file://' + path.join(__dirname, 'manual', 'index.html'));
  const fill = (pages) => p.evaluate((pages) => {
    document.querySelector('.toc').innerHTML = [...document.querySelectorAll('[data-toc]')]
      .map((s, i) => `<li><a href="#${s.id}">${s.dataset.toc}<span>${pages[i] ?? 0}</span></a></li>`).join('');
    return [...document.querySelectorAll('[data-toc] h1')].map((h) => h.textContent);
  }, pages);
  const print = () => p.pdf({ path: out, preferCSSPageSize: true, printBackground: true, outline: true, tagged: true });
  const heads = await fill([]);
  await p.evaluate(() => document.fonts.ready);
  await print();
  const text = execFileSync('pdftotext', ['-layout', out, '-']).toString().split('\f');
  // Each part starts its page with its heading.
  const pages = heads.map((h) => text.findLastIndex((t) => t.trimStart().startsWith(h.slice(0, 24))) + 1);
  if (pages.includes(0)) throw new Error('a heading is missing: ' + pages);
  await fill(pages);
  await print();
  await b.close();
  console.log(out, 'pages', pages.join(' '));
})();
