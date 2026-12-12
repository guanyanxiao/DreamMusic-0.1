const { decryptQrc } = require('qrc-decoder');
const HDR = { 'User-Agent': 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/120', 'Referer': 'https://y.qq.com/portal/player.html' };

async function j(url) {
  const r = await fetch(url, { headers: HDR });
  const t = await r.text();
  try { return JSON.parse(t); } catch (e) { return { _raw: t.slice(0, 300) }; }
}

function tryDecrypt(buf) {
  for (const head of [4, 0, 8, 12, 2, 1]) {
    let b = buf.subarray(head);
    b = b.subarray(0, b.length - (b.length % 8));
    if (!b.length) continue;
    try {
      const xml = decryptQrc(Buffer.from(b).toString('hex'));
      if (xml && xml.indexOf('QrcInfos') >= 0) return { head, xml };
    } catch (e) { }
  }
  return null;
}

(async () => {
  const q = process.argv.slice(2).join(' ') || '晴天 周杰伦';
  const s = await j('https://c.y.qq.com/soso/fcgi-bin/client_search_cp?format=json&n=5&p=1&w=' + encodeURIComponent(q));
  const c = (s?.data?.song?.list || [])[0];
  if (!c) return console.log('无搜索结果');
  console.log('匹配', c.songmid, c.songname, c.interval + 's');
  const data = { comm: { ct: 11, cv: '1003006' }, req: { module: 'music.musichallSong.PlayLyricInfo', method: 'GetPlayLyricInfo', param: { songMID: c.songmid, songID: c.songid || 0, qrc: 1, format: 6 } } };
  const r = await j('https://u.y.qq.com/cgi-bin/musicu.fcg?data=' + encodeURIComponent(JSON.stringify(data)));
  const d = r?.req?.data;
  const buf = Buffer.from(d.lyric, 'base64');
  console.log('qrc=', d.qrc, 'bytes=', buf.length, 'mod8=', buf.length % 8);
  const got = tryDecrypt(buf);
  if (!got) return console.log('解密全部失败');
  console.log('跳过头部', got.head, '字节，解密长度', got.xml.length);
  console.log(got.xml.slice(0, 700));
})();