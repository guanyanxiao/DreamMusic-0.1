/* 出厂预设：定稿的那套外观与默认开关。
   只有 localStorage 里一个 dm.* 都没有时才写入（= 全新安装，或刚点过「恢复默认设置」），
   老用户升级不会被动覆盖。
   刻意不含：喜欢、歌单、最近播放、问候称呼、背景图（个人内容 / 本机素材路径）。 */
(function () {
  var PRESET = {
    'dm.theme': 'crimson',
    'dm.light': '0',
    'dm.lightOverride': '',
    'dm.accentFrom': 'theme',
    'dm.palette': 'violet',
    'dm.bgmode': 'aurora',
    'dm.bgFrom': 'theme',
    'dm.bgFromV2': '1',
    'dm.ripple': '1',
    'dm.ripset': 'low',
    'dm.rip.amp': '380',
    'dm.rip.rad': '1',
    'dm.rip.res': '5',
    'dm.rip.damp': '0.8',
    'dm.lyricAlign': 'center',
    'dm.npmode': 'disc',
    'dm.fx': '{"rate":1,"keepPitch":false,"semitones":0,"eqEnabled":false,"eqPreset":"Flat","eqGains":[0,0,0,0,0,0,0,0,0,0]}',
    'dm.exp': '{"contrast":"auto","vfx":"auto","perf":"auto","scale":100,"seek":"wave","waveRainbow":true,"lyrCenter":true,"karaoke":false,"longNote":true,"lyrColor":"auto","cover":"immersive","ignoreArt":true,"ctl":{"ab":true,"eq":true,"queue":true,"mini":false,"spec":true,"sleep":true,"lyrics":true,"audioOut":true,"immersive":true}}',
    'dm.railLayout': '{"order":["home","library","liked","playlists","stats","settings","__div__","radio","openfiles","artists","podcast"],"hidden":[]}'
  };

  try {
    for (var i = 0; i < localStorage.length; i++) {
      var k = localStorage.key(i);
      if (k && k.indexOf('dm.') === 0) return;
    }
    for (var p in PRESET) {
      if (Object.prototype.hasOwnProperty.call(PRESET, p)) localStorage.setItem(p, PRESET[p]);
    }
  } catch (e) {}
})();