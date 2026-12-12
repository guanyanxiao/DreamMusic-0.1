// 第二轮：上轮没抓到的少数几首，换个搜法再试（只搜歌名、放宽时长），并试网易云逐字（yrc）
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const { decryptQrc } = require('qrc-decoder');

const HDR = {
  'User-Agent': 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/120 Safari/537.36',
  'Referer': 'https://y.qq.com/portal/player.html',
};
const OUT_DIR = path.join(process.env.APPDATA, 'DreamMusic', 'wordlrc');
const LIB = JSON.parse(fs.readFileSync(path.join(__dirname, 'library.json'), 'utf8'));
const sleep = ms => new Promise(r => setTimeout(r, ms));

const TARGETS = [
  '树叶落地', '打上花火', '外婆桥', '好想爱这个世界啊', '直破穹苍',
  '安然无恙', '心妖', 'So Weak', '没出息', '文艺复兴的皓神', '看完这场演出就去告白好吗',
];

const norm = s => (s || '').toLowerCase().replace(/[（(\[【].*?[）)\]】]/g, '').replace(/[\s\-_·'"“”‘’.,，。!！?？:：;；/\\|&+~`]/g, '');
const fmt = ms => `${String(Math.floor(ms / 60000)).padStart(2, '0')}:${String(Math.floor((ms % 60000) / 1000)).padStart(2, '0')}.${String(Math.floor((ms % 1000) / 10)).padStart(2, '0')}`;

async function jget(url, ref) {
  const r = await fetch(url, { headers: Object.assign({}, HDR, ref ? { Referer: ref } : {}) });
  const t = await r.text();
  try { return JSON.parse(t); } catch (e) { return null; }
}

function parseQrcXml(xml) {
  const m = /LyricContent="([\s\S]*?)"\s*\/?>/.exec(xml);
  if (!m) return null;
  const body = m[1].replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&#10;/g, '\n').replace(/&amp;/g, '&');
  const out = [];
  for (const raw of body.split('\n')) {
    const line = raw.trim();
    if (!line) continue;
    const head = /^\[(\d+),(\d+)\](.*)$/.exec(line);
    if (!head) continue;
    const start = +head[1];
    const rest = head[3];
    const firstParen = rest.indexOf('(');
    const lead = firstParen > 0 ? rest.slice(0, firstParen) : '';
    const words = [];
    const re = /\((\d+),(\d+)(?:,\d+)?\)([^()]*)/g;
    let mm, text = '';
    if (lead) { words.push({ t: start, s: lead }); text += lead; }
    while ((mm = re.exec(rest))) {
      if (mm[3]) words.push({ t: +mm[1], s: mm[3] });
      text += mm[3];
    }
    if (words.length && text.trim()) out.push({ t: start, words });
  }
  return out;
}

// 网易云 yrc: [start,dur](start,dur,0)字(start,dur,0)字...
function parseYrc(body) {
  const out = [];
  for (const raw of String(body || '').split('\n')) {
    const line = raw.trim();
    if (!line) continue;
    const head = /^\[(\d+),(\d+)\](.*)$/.exec(line);
    if (!head) continue;
    const start = +head[1];
    const rest = head[3];
    const firstParen = rest.indexOf('(');
    const lead = firstParen > 0 ? rest.slice(0, firstParen) : '';
    const words = [];
    const re = /\((\d+),(\d+),(?:\d+)\)([^()]*)/g;
    let mm, text = '';
    if (lead) { words.push({ t: start, s: lead }); text += lead; }
    while ((mm = re.exec(rest))) {
      if (mm[2]) words.push({ t: +mm[1], s: mm[2] });
      text += mm[2];
    }
    if (words.length && text.trim()) out.push({ t: start, words });
  }
  return out;
}

const toElrc = lines => lines.map(l => `[${fmt(l.t)}]` + l.words.map(w => `<${fmt(w.t)}>${w.s}`).join('')).join('\n') + '\n';

async function qqTry(it) {
  const tries = [it.title, norm(it.title), `${it.title} ${it.artist}`];
  for (const q of tries) {
    const s = await jget('https://c.y.qq.com/soso/fcgi-bin/client_search_cp?format=json&n=10&p=1&w=' + encodeURIComponent(q));
    const list = s?.data?.song?.list || [];
    const t = norm(it.title);
    const pick = list
      .map(c => ({ c, sc: (norm(c.songname) === t ? 60 : norm(c.songname).includes(t) ? 40 : 0) + (Math.abs(c.interval - it.dur) <= 6 ? 20 : -Math.min(30, Math.abs(c.interval - it.dur) / 4)) }))
      .sort((a, b) => b.sc - a.sc)[0];
    if (!pick || pick.sc < 40) { await sleep(200); continue; }
    const d = { comm: { ct: 11, cv: '1003006' }, req: { module: 'music.musichallSong.PlayLyricInfo', method: 'GetPlayLyricInfo', param: { songMID: pick.c.songmid, songID: pick.c.songid || 0, qrc: 1, format: 6 } } };
    const r = await jget('https://u.y.qq.com/cgi-bin/musicu.fcg?data=' + encodeURIComponent(JSON.stringify(d)));
    const dd = r?.req?.data;
    if (dd?.qrc && dd.lyric) {
      try {
        const lines = parseQrcXml(decryptQrc(dd.lyric));
        if (lines && lines.length > 3) return { lines, from: 'qq:' + pick.c.songname };
      } catch (e) {}
    }
    await sleep(200);
  }
  return null;
}

async function neTry(it) {
  const s = await jget('https://music.163.com/api/search/get?s=' + encodeURIComponent(it.title + ' ' + it.artist) + '&type=1&limit=8', 'https://music.163.com/');
  const songs = s?.result?.songs || [];
  for (const c of songs.slice(0, 4)) {
    const r = await jget(`https://music.163.com/api/song/lyric/v1?id=${c.id}&cp=false&tv=0&lv=0&rv=0&kv=0&yv=0&ytv=0&yrv=0`, 'https://music.163.com/');
    const y = r?.yrc?.lyric;
    if (y) {
      const lines = parseYrc(y);
      if (lines.length > 3) return { lines, from: '163:' + c.name };
    }
    await sleep(200);
  }
  return null;
}

(async () => {
  for (const key of TARGETS) {
    const it = LIB.find(x => x.title.includes(key));
    if (!it) { console.log('跳过', key); continue; }
    process.stdout.write(`${it.title} ... `);
    let got = await qqTry(it);
    if (!got) got = await neTry(it);
    if (!got) { console.log('仍然没有'); continue; }
    const hash = crypto.createHash('sha1').update(it.path.toLowerCase()).digest('hex').slice(0, 16);
    fs.writeFileSync(path.join(OUT_DIR, hash + '.lrc'), '\ufeff' + toElrc(got.lines), 'utf8');
    console.log('补上', got.lines.length, '行 ←', got.from);
    await sleep(200);
  }
})();