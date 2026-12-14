// 最小 ZIP 打包器：只做 store（不压缩已压缩的 exe）与 deflate 两种方式。
// 目的：绕过 PS 5.1 Compress-Archive 用反斜杠做分隔符、以及中文名乱码的问题。
// 输出标准 ZIP：路径用 / 分隔，文件名用 UTF-8 并置 general purpose bit 11。

const fs = require('fs');
const path = require('path');
const zlib = require('zlib');

// ── CRC32 ──
const CRC_TABLE = (() => {
  const t = new Int32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c;
  }
  return t;
})();

function crc32(buf) {
  let c = 0 ^ -1;
  for (let i = 0; i < buf.length; i++) c = (c >>> 8) ^ CRC_TABLE[(c ^ buf[i]) & 0xff];
  return (c ^ -1) >>> 0;
}

// ── DOS 时间 ──
function dosDateTime(d) {
  const time = ((d.getHours() & 0x1f) << 11) | ((d.getMinutes() & 0x3f) << 5) | ((d.getSeconds() / 2) & 0x1f);
  const date = (((d.getFullYear() - 1980) & 0x7f) << 9) | (((d.getMonth() + 1) & 0x0f) << 5) | (d.getDate() & 0x1f);
  return { time, date };
}

/**
 * @param {string} outPath 输出 zip 路径
 * @param {Array<{src:string, name:string}>} entries 条目，name 为 zip 内路径（用 /）
 */
function makeZip(outPath, entries) {
  const locals = [];
  const centrals = [];
  let offset = 0;

  for (const e of entries) {
    const data = fs.readFileSync(e.src);
    const nameBuf = Buffer.from(e.name, 'utf8');
    const crc = crc32(data);
    const st = fs.statSync(e.src);
    const { time, date } = dosDateTime(st.mtime);

    // 已压缩格式（exe/dll/zip）用 store，文本用 deflate
    const ext = path.extname(e.src).toLowerCase();
    const compressible = ['.txt', '.html', '.htm', '.md', '.json', '.js', '.css'].includes(ext);
    const method = compressible ? 8 : 0;
    const body = compressible ? zlib.deflateRawSync(data, { level: 9 }) : data;

    // Local file header
    const lh = Buffer.alloc(30);
    lh.writeUInt32LE(0x04034b50, 0);
    lh.writeUInt16LE(20, 4);            // version needed
    lh.writeUInt16LE(0x0800, 6);        // bit 11 = UTF-8 filename
    lh.writeUInt16LE(method, 8);
    lh.writeUInt16LE(time, 10);
    lh.writeUInt16LE(date, 12);
    lh.writeUInt32LE(crc, 14);
    lh.writeUInt32LE(body.length, 18);
    lh.writeUInt32LE(data.length, 22);
    lh.writeUInt16LE(nameBuf.length, 26);
    lh.writeUInt16LE(0, 28);
    locals.push(lh, nameBuf, body);

    // Central directory header
    const ch = Buffer.alloc(46);
    ch.writeUInt32LE(0x02014b50, 0);
    ch.writeUInt16LE(20, 4);            // version made by
    ch.writeUInt16LE(20, 6);            // version needed
    ch.writeUInt16LE(0x0800, 8);        // UTF-8 flag
    ch.writeUInt16LE(method, 10);
    ch.writeUInt16LE(time, 12);
    ch.writeUInt16LE(date, 14);
    ch.writeUInt32LE(crc, 16);
    ch.writeUInt32LE(body.length, 20);
    ch.writeUInt32LE(data.length, 24);
    ch.writeUInt16LE(nameBuf.length, 28);
    ch.writeUInt16LE(0, 30);            // extra len
    ch.writeUInt16LE(0, 32);            // comment len
    ch.writeUInt16LE(0, 34);            // disk number
    ch.writeUInt16LE(0, 36);            // internal attrs
    ch.writeUInt32LE(0, 38);            // external attrs
    ch.writeUInt32LE(offset, 42);       // local header offset
    centrals.push(ch, nameBuf);

    offset += lh.length + nameBuf.length + body.length;
  }

  const cdBuf = Buffer.concat(centrals);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(cdBuf.length, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);

  fs.writeFileSync(outPath, Buffer.concat([...locals, cdBuf, eocd]));
  return fs.statSync(outPath).size;
}

// ── main ──
const root = 'D:/code/mys-desk/devdesk';
const rel = path.join(root, 'release');
const folder = '研发效能台';

// 打包前先把构建产物同步到 release/。
// 之前这里直接读 release/devdesk.exe，而那个文件没人更新，
// 导致「明明重新编译了，包里还是旧版本」——踩过一次，别再踩。
const buildExe = path.join(root, 'target', 'release', 'devdesk.exe');
const buildDll = path.join(root, 'vendor', 'WebView2Loader.dll');

for (const [src, dst] of [
  [buildExe, path.join(rel, 'devdesk.exe')],
  [buildDll, path.join(rel, 'WebView2Loader.dll')],
]) {
  if (!fs.existsSync(src)) {
    console.error('缺少构建产物:', src, '（先运行 cargo build --release）');
    process.exit(1);
  }
  fs.mkdirSync(rel, { recursive: true });
  fs.copyFileSync(src, dst);
  const sz = fs.statSync(dst).size;
  const mt = fs.statSync(dst).mtime.toISOString();
  console.log('同步:', path.basename(dst), sz, 'bytes', mt);
}

const entries = [
  { src: path.join(rel, 'devdesk.exe'), name: `${folder}/研发效能台.exe` },
  { src: path.join(rel, 'WebView2Loader.dll'), name: `${folder}/WebView2Loader.dll` },
  { src: path.join(root, '说明.txt'), name: `${folder}/说明.txt` },
];

// 版本号直接读 Cargo.toml，避免手写数字和实际版本脱节
let ver = '0.0.0';
try {
  const cargo = fs.readFileSync(path.join(root, 'Cargo.toml'), 'utf8');
  const m = cargo.match(/^\s*version\s*=\s*"([^"]+)"/m);
  if (m) ver = m[1];
} catch (e) {}

for (const e of entries) {
  if (!fs.existsSync(e.src)) {
    console.error('缺少文件:', e.src);
    process.exit(1);
  }
}

const out = path.join(rel, `研发效能台-v${ver}.zip`);
if (fs.existsSync(out)) fs.unlinkSync(out);

const size = makeZip(out, entries);
console.log('ZIP:', out);
console.log('SIZE:', (size / 1024).toFixed(1), 'KB');
