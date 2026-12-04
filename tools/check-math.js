#!/usr/bin/env node
// Typeset every equation the reader shows, the way the reader does, and list the ones KaTeX
// refuses, grouped by error. Needs `stacks serve` running; uses the KaTeX version app.js pins.
//
//   node tools/check-math.js [--url http://127.0.0.1:7878] [--library ~/Stacks] [key...]
//
// Exits 1 if any equation fails (including the built-in examples of what tex.js fixes).
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const { TEX_MACROS, texForKatex } = require('../assets/web/tex.js');

const args = process.argv.slice(2);
const opt = (name, dflt) => {
  const i = args.indexOf(name);
  return i < 0 ? dflt : args.splice(i, 2)[1];
};
const url = opt('--url', 'http://127.0.0.1:7878');
const library = opt('--library', process.env.STACKS_LIBRARY || path.join(require('os').homedir(), 'Stacks'));

// What tex.js must make typesettable.
const EXAMPLES = [
  '{\\color[rgb]{0.45,0.01,0.92}\\mathcal{T}(X)}',
  '\\textcolor[RGB]{255,0,0}{x} + {\\color[HTML]{00FF00} y} + {\\color[gray]{0.5} z}',
  'x = 1 \\tag {1}\\tag{11}',
  'a_1 + \\hdots + a_n',
  '\\mathchoice{\\hbox{\\pagecolor{black!10}$x$}}{x}{x}{x}',
  '\\underbrace{P(X)}_{\\text{\\emph{{\\color[rgb]{0,0.88,0}verifiable metrics}}}}',
];

const decode = (s) => s.replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&amp;/g, '&');

(async () => {
  const pinned = fs.readFileSync(path.join(__dirname, '../assets/web/app.js'), 'utf8').match(/const KATEX = '([^']+)'/)[1];
  const sandbox = { module: { exports: {} } };
  sandbox.exports = sandbox.module.exports;
  vm.runInNewContext(await (await fetch(pinned + '.js')).text(), sandbox);
  const katex = sandbox.module.exports.render ? sandbox.module.exports : sandbox.katex;

  const failures = {}; // error -> [[key, tex]]
  let total = 0;
  const check = (key, tex, displayMode) => {
    total++;
    // Typesets, but wrongly: a line break before a command, in inline math outside an
    // environment (a matrix, say), is escaped TeX (`\\mathcal{V}`) from a converter that
    // treated the TeX as markdown text.
    if (!displayMode && /\\\\[a-zA-Z]/.test(tex) && !tex.includes('\\begin{')) {
      (failures['Escaped TeX (\\\\ before a command in inline math)'] ||= []).push([key, tex]);
      return;
    }
    try {
      katex.renderToString(texForKatex(tex), { displayMode, throwOnError: true, strict: 'ignore', macros: { ...TEX_MACROS } });
    } catch (e) {
      const why = e.message.replace(/^KaTeX parse error: /, '').replace(/ at (position|end of input).*$/s, '');
      (failures[why] ||= []).push([key, tex]);
    }
  };

  EXAMPLES.forEach((tex) => check('(example)', tex, true));
  const keys = args.length ? args : fs.readdirSync(path.join(library, 'items'));
  for (const key of keys) {
    const res = await fetch(`${url}/api/items/${encodeURIComponent(key)}/content`);
    if (!res.ok) continue; // not converted (yet)
    const html = (await res.json()).html || '';
    for (const m of html.matchAll(/<span class="math (math-inline|math-display)">([\s\S]*?)<\/span>/g)) {
      check(key, decode(m[2]), m[1] === 'math-display');
    }
  }

  const groups = Object.entries(failures).sort((a, b) => b[1].length - a[1].length);
  const bad = groups.reduce((n, [, v]) => n + v.length, 0);
  console.log(`${total} equations, ${bad} not typeset`);
  for (const [why, list] of groups) {
    console.log(`\n${list.length} × ${why}`);
    for (const [key, tex] of list.slice(0, 5)) console.log(`  ${key}: ${JSON.stringify(tex.trim().slice(0, 120))}`);
    if (list.length > 5) console.log(`  … in ${[...new Set(list.map(([k]) => k))].join(', ')}`);
  }
  process.exit(bad ? 1 : 0);
})();
