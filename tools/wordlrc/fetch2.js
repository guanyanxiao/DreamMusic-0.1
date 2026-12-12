// 抓取 QQ 音乐逐字歌词（QRC），转成增强 LRC 存到 AppData 缓存。
// 用法: node fetch.js [--limit N] [--only "关键词"] [--c 6]
// 输出: %APPDATA%\DreamMusic\wordlrc\<sha1(小写全路径)前16位>.lrc
// 键算法必须和宿主 PlayerBridge.WordLyricFile 一致。
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');

const HDR = {
  'User-Agent': 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/120 Safari/537.36',
  'Referer': 'https://y.qq.com/portal/player.html',
};

const OUT_DIR = path.join(process.env.APPDATA, 'DreamMusic', 'wordlrc');
const LIB = JSON.parse(fs.readFileSync(path.join(__dirname, 'library.json'), 'utf8'));

const args = process.argv.slice(2);
const argOf = (k, d) => { const i = args.indexOf(k); return i >= 0 ? args[i + 1] : d; };
const limit = parseInt(argOf('--limit', '0'), 10) || 0;
const only = argOf('--only', '');
const CONC = parseInt(argOf('--c', '5'), 10) || 5;

let decryptQrc = null;
try {
  const m = require('qrc-decoder');
  decryptQrc = m.decryptQrc || null;
} catch (e) {
  console.error('qrc-decoder 未安装:', e.message);
}

const sleep = ms => new Promise(r => setTimeout(r, ms));

function norm(s) {
  return (s || '').toLowerCase()
    .replace(/[（(\[【].*?[）)\]】]/g, '')
    .replace(/[\s\-_·'"“”‘’.,，。!！?？:：;；/\\|&+~`]/g, '');
}

function bigrams(s) {
  const set = new Set();
  for (let i = 0; i < s.length - 1; i++) set.add(s.slice(i, i + 2));
  return set;
}

function sim(a, b) {
  const A = bigrams(a), B = bigrams(b);
  if (!A.size || !B.size) return a === b ? 1 : 0;
  let hit = 0;
  A.forEach(x => { if (B.has(x)) hit++; });
  return (2 * hit) / (A.size + B.size);
}

async function getJSON(url) {
  const r = await fetch(url, { headers: HDR, signal: AbortSignal.timeout(15000) });
  const t = await r.text();
  try { return JSON.parse(t); } catch (e) { return null; }
}

async function search(q) {
  const u = 'https://c.y.qq.com/soso/fcgi-bin/client_search_cp?format=json&n=10&p=1&w=' + encodeURIComponent(q);
  const j = await getJSON(u);
  const list = j && j.data && j.data.song && j.data.song.list;
  return Array.isArray(list) ? list : [];
}

function pick(cands, lib) {
  const t = norm(lib.title), ar = norm(lib.artist);
  let best = null;
  for (const c of cands) {
    const ct = norm(c.songname);
    const singers = (c.singer || []).map(s => norm(s.name)).join('');
    let score = sim(t, ct) * 100;
    if (ar && singers) {
      if (singers.includes(ar) || ar.includes(singers)) score += 25;
      else score -= 18;
    }
    const dd = Math.abs((c.interval || 0) - lib.dur);
    if (dd <= 3) score += 18;
    else if (dd <= 6) score += 8;
    else if (dd > 12) score -= Math.min(40, dd / 3);
    if (!best || score > best.score) best = { score, song: c, dd };
  }
  return best;
}

function unescapeXml(s) {
  return s.replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&lt;/g, '<').replace(/&gt;/g, '>')
    .replace(/&#10;/g, '\n').replace(/&#13;/g, '').replace(/&amp;/g, '&');
}

function fmt(ms) {
  const m = Math.floor(ms / 60000);
  const s = Math.floor((ms % 60000) / 1000);
  const c = Math.floor((ms % 1000) / 10);
  return `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}.${String(c).padStart(2, '0')}`;
}

// QRC 明文: [start,dur]首字(字start,dur,0)字(start,dur,0)...
function parseQrc(xml) {
  const m = /LyricContent="([\s\S]*?)"\s*\/?>/.exec(xml);
  if (!m) return null;
  const body = unescapeXml(m[1]);
  const lines = [];
  for (const raw of body.split('\n')) {
    const line = raw.trim();
    if (!line) continue;
    const head = /^\[(\d+),(\d+)\](.*)$/.exec(line);
    if (!head) continue;
    const start = +head[1], dur = +head[2], rest = head[3];

    // 第一个括号前可能还有字（QRC 里首字常常不带时间戳），补到行首时间上
    const firstParen = rest.indexOf('(');
    const lead = firstParen > 0 ? rest.slice(0, firstParen) : '';

    const words = [];
    const re = /\((\d+),(\d+)(?:,\d+)?\)([^()]*)/g;
    let mm, plain = '';
    if (lead) { words.push({ t: start, d: 200, s: lead }); plain += lead; }
    while ((mm = re.exec(rest))) {
      const txt = mm[3];
      if (txt) words.push({ t: +mm[1], d: +mm[2], s: txt });
      plain += txt;
    }
    if (!words.length) {
      const t2 = rest.replace(/\(\d+,\d+(?:,\d+)?\)/g, '').trim();
      if (t2) lines.push({ start, dur, words: [{ t: start, d: dur, s: t2 }], text: t2 });
      continue;
    }
    lines.push({ start, dur, words, text: plain });
  }
  return lines.filter(l => l.text.trim().length > 0);
}

function toElrc(lines) {
  const out = [];
  for (const l of lines) {
    let s = `[${fmt(l.start)}]`;
    for (const w of l.words) s += `<${fmt(w.t)}>${w.s}`;
    out.push(s);
  }
  return out.join('\n') + '\n';
}

async function fetchLyric(mid, songid) {
  const data = {
    comm: { ct: 11, cv: '1003006' },
    req: {
      module: 'music.musichallSong.PlayLyricInfo',
      method: 'GetPlayLyricInfo',
      param: { songMID: mid, songID: songid || 0, qrc: 1, format: 6 },
    },
  };
  const u = 'https://u.y.qq.com/cgi-bin/musicu.fcg?data=' + encodeURIComponent(JSON.stringify(data));
  const j = await getJSON(u);
  const d = j && j.req && j.req.data;
  if (!d) return null;
  if (!d.qrc || !d.lyric) return null;
  if (!decryptQrc) return null;
  try {
    const xml = decryptQrc(d.lyric);
    if (!xml || xml.indexOf('LyricContent') < 0) return null;
    return parseQrc(xml);
  } catch (e) {
    return null;
  }
}

async function job(it) {
  const q = `${it.title} ${it.artist}`.trim();
  const rec = { rel: it.rel, title: it.title, artist: it.artist, dur: it.dur, status: 'nomatch' };
  try {
    const cands = await search(q);
    const best = pick(cands, it);
    if (!best || best.score < 55 || best.dd > 20) {
      rec.score = best ? Math.round(best.score) : 0;
      return rec;
    }
    rec.match = `${best.song.songname} / ${(best.song.singer || []).map(s => s.name).join(',')}`;
    rec.score = Math.round(best.score);
    rec.dd = Math.round(best.dd);
    const lines = await fetchLyric(best.song.songmid, best.song.songid);
    if (!lines || lines.length < 4) { rec.status = 'no-qrc'; return rec; }
    const key = crypto.createHash('sha1').update(it.path.toLowerCase()).digest('hex').slice(0, 16);
    fs.writeFileSync(path.join(OUT_DIR, key + '.lrc'), '\ufeff' + toElrc(lines), 'utf8');
    rec.status = 'ok';
    rec.key = key;
    rec.lines = lines.length;
    rec.words = lines.reduce((a, l) => a + l.words.length, 0);
    return rec;
  } catch (e) {
    rec.status = 'error';
    rec.err = e.message;
    return rec;
  }
}

async function main() {
  if (!decryptQrc) return;
  fs.mkdirSync(OUT_DIR, { recursive: true });

  let list = LIB;
  if (only) list = list.filter(x => (x.title + x.artist + x.rel).includes(only));
  if (limit) list = list.slice(0, limit);

  const results = new Array(list.length);
  let cursor = 0, done = 0;
  const t0 = Date.now();

  async function worker() {
    while (true) {
      const i = cursor++;
      if (i >= list.length) return;
      const r = await job(list[i]);
      results[i] = r;
      done++;
      const tag = r.status === 'ok' ? `命中 ${r.lines}行/${r.words}字` : (r.status === 'no-qrc' ? '无逐字' : (r.status === 'error' ? '出错' : '无匹配'));
      console.log(`[${done}/${list.length}] ${r.title} - ${r.artist} ... ${tag}`);
      await sleep(120);
    }
  }

  await Promise.all(Array.from({ length: CONC }, () => worker()));

  const report = results.filter(Boolean);
  fs.writeFileSync(path.join(__dirname, 'report.json'), JSON.stringify(report, null, 1), 'utf8');
  const ok = report.filter(r => r.status === 'ok').length;
  const noq = report.filter(r => r.status === 'no-qrc').length;
  const nom = report.filter(r => r.status === 'nomatch').length;
  console.log(`\n== 完成 == 命中 ${ok} / 无逐字 ${noq} / 无匹配 ${nom} / 总计 ${report.length}，用时 ${Math.round((Date.now() - t0) / 1000)}s`);
}

main();