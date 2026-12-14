const fs = require('fs');
const s = fs.readFileSync('D:/code/mys-desk/workbench/token-balance.html', 'utf8');

const renderers = ['renderRing','renderUsed','renderReset','renderBanner','renderStamp'];

function bodyOf(name) {
  const marker = 'function ' + name + '(';
  const i = s.indexOf(marker);
  if (i === -1) return '';
  let depth = 0, started = false, end = i;
  for (let j = i; j < s.length; j++) {
    const c = s[j];
    if (c === '{') { depth++; started = true; }
    else if (c === '}') { depth--; if (started && depth === 0) { end = j; break; } }
  }
  return s.slice(i, end + 1);
}

let cross = [];
renderers.forEach(r => {
  const b = bodyOf(r);
  renderers.forEach(o => {
    if (o !== r && b.indexOf(o + '(') !== -1) cross.push(r + ' -> ' + o);
  });
});
console.log('渲染函数互调检查:', cross.length ? '发现环路! ' + cross.join(', ') : '无互调，单向 ✓');

const ra = bodyOf('refreshAll');
const inRa = renderers.filter(r => ra.indexOf(r + '(') !== -1);
console.log('refreshAll 调度了:', inRa.join(', '), '(' + inRa.length + '/5)');
