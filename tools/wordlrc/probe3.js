const { decryptQrc } = require('qrc-decoder');
const HDR = { 'User-Agent': 'Mozilla/5.0 Chrome/120', 'Referer': 'https://y.qq.com/' };
const j = async u => { const r = await fetch(u, { headers: HDR }); const t = await r.text(); try { return JSON.parse(t); } catch (e) { return null; } };

(async () => {
  const s = await j('https://c.y.qq.com/soso/fcgi-bin/client_search_cp?format=json&n=5&p=1&w=' + encodeURIComponent('一步一念 尹昔眠'));
  const c = s.data.song.list[0];
  console.log('选', c.songname, c.songmid);
  const d = { comm: { ct: 11, cv: '1003006' }, req: { module: 'music.musichallSong.PlayLyricInfo', method: 'GetPlayLyricInfo', param: { songMID: c.songmid, songID: c.songid, qrc: 1, format: 6 } } };
  const r = await j('https://u.y.qq.com/cgi-bin/musicu.fcg?data=' + encodeURIComponent(JSON.stringify(d)));
  const xml = decryptQrc(r.req.data.lyric);
  const m = /LyricContent="([\s\S]*?)"\s*\/?>/.exec(xml);
  const body = m[1].replace(/&#10;/g, '\n');
  console.log(JSON.stringify(body.split('\n').slice(3, 6)));
})();
