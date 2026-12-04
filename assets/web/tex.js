// TeX that LaTeX reads but KaTeX does not, rewritten just before typesetting. The page and
// tools/check-math.js both use this file, so the check sees what readers see.

// Commands KaTeX lacks, as KaTeX macros.
const TEX_MACROS = { '\\hdots': '\\dots' };

// xcolor's `\color[model]{spec}` as the hex color KaTeX reads; null for a spec it cannot read.
function xcolorHex(model, spec) {
  const n = spec.split(',').map(Number);
  const hex = (v) => n.length && n.every((x) => x >= 0 && x <= v) && '#' + n.map((x) => Math.round((x * 255) / v).toString(16).padStart(2, '0')).join('');
  if (model === 'HTML') return /^[0-9a-fA-F]{6}$/.test(spec.trim()) ? '#' + spec.trim() : null;
  if (model === 'gray' && n.length === 1) n.push(n[0], n[0]);
  if (n.length !== 3) return null;
  return hex(model === 'RGB' ? 255 : 1) || null;
}

function texForKatex(tex) {
  return tex
    .replace(/\\(color|textcolor|colorbox)\s*\[(rgb|RGB|HTML|gray)\]\s*\{([^{}]*)\}/g, (m, cmd, model, spec) => {
      const c = xcolorHex(model, spec);
      return c ? `\\${cmd}{${c}}` : m;
    })
    // A highlight behind the equation: drop it.
    .replace(/\\pagecolor\s*\{[^{}]*\}/g, '')
    // PDF conversion sometimes writes an equation's number twice (`\tag{3}\tag{3}`), which
    // KaTeX, like LaTeX, refuses. Keep the last one.
    .replace(/(?:\\tag\*?\s*\{[^{}]*\}\s*)+(\\tag\*?\s*\{[^{}]*\})/g, '$1');
}

if (typeof module !== 'undefined') module.exports = { TEX_MACROS, texForKatex };
