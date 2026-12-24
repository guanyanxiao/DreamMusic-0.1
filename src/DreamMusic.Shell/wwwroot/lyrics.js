/* ==================================================================
   梦之音乐 · 歌词页（lyrics.js）  零依赖，自包含
   ------------------------------------------------------------------
   ✔ 自动在播放条插一个「词」按钮；点了打开全屏歌词层
   ✔ .lrc 解析：[mm:ss.xx] / [mm:ss.xxx] / 一行多时间戳 / [offset:]
   ✔ 双语：同一时间戳的第二行自动当译文，降一号显示
   ✔ 当前行放大抬亮 + 左侧强调条，上下行按已播/未播分两档
   ✔ 点任意一行跳到那句；Esc 或点关闭退出
   ✔ 拿不到歌词就安静显示空态，不抛错、不弹窗

   宿主协议（C# → JS）：
     { type:'lyric', text:'<lrc 原文>', path:'xxx.lrc' }
   JS → C#：
     { cmd:'lyric', path:'<音轨绝对路径>' }   // 请求读取同名 .lrc
     { cmd:'seek', value: <秒> }              // 点歌词跳转
   ================================================================== */
(function () {
  'use strict';

  var LYRICS = [];        // [{ t, text, tr }]
  var curIdx = -1;
  var isOpen = false;
  var els = null;
  var timer = null;
  var lastKey = '';
  var lastTy = '';

  /* 共用帧循环：三个歌词面板都挂这里，可见时按屏幕刷新率跑，
     最小化/隐藏时 rAF 自动停（只解析音频，不做渲染），回来再续上。
     省电档/省电分级降到 20fps。返回注销函数，面板关闭时摘掉。 */
  var frameFns = [];
  var frameOn = false;
  var frameLast = 0;
  var frameRaf = 0, frameTimer = 0;
  var frameDts = [];        // 最近 60 帧耗时
  var downSince = 0, upSince = 0;

  function frameP90() {
    var a = frameDts.slice().sort(function (x, y) { return x - y; });
    return a[Math.floor(a.length * 0.9)];
  }

  /* 自动分级：p90 帧耗时 >24ms 持续 2 秒降档，恢复到 <17ms 持续 2 秒升回 */
  function frameWatch(dt) {
    if (dt > 200) return;                  // 调试器/断点造成的长帧不参与
    frameDts.push(dt);
    if (frameDts.length < 60) return;
    var b = document.body;
    var now = performance.now();
    var p90 = frameP90();
    if (b.classList.contains('perf-down')) {
      if (p90 < 17) {
        if (!upSince) upSince = now;
        else if (now - upSince > 2000) { b.classList.remove('perf-down'); upSince = 0; downSince = 0; }
      } else upSince = 0;
    } else if (b.dataset.perf === 'auto') {
      if (p90 > 24) {
        if (!downSince) downSince = now;
        else if (now - downSince > 2000) { b.classList.add('perf-down'); downSince = 0; upSince = 0; }
      } else downSince = 0;
    }
    frameDts.length = 0;
  }

  function frameWanted() {
    if (document.hidden || document.body.classList.contains('perf-lite')) return false;
    for (var i = 0; i < frameFns.length; i++) {
      var f = frameFns[i];
      if (!f.active || f.active()) return true;
    }
    return false;
  }

  function frameCancel() {
    if (frameRaf) { cancelAnimationFrame(frameRaf); frameRaf = 0; }
    if (frameTimer) { clearTimeout(frameTimer); frameTimer = 0; }
  }

  function frameStop() {
    frameCancel();
    frameOn = false;
    frameLast = 0;
  }

  function frameSchedule() {
    var b = document.body;
    if (b.classList.contains('perf-eco')) {
      frameTimer = setTimeout(function () { frameTimer = 0; frameRun(performance.now()); }, 50);
    } else {
      frameRaf = requestAnimationFrame(frameRun);
    }
  }

  function frameRun(ts) {
    frameRaf = 0;
    if (typeof ts !== 'number') ts = performance.now();
    if (!frameWanted()) { frameOn = false; frameLast = 0; return; }
    var dt = frameLast ? ts - frameLast : 16;
    frameLast = ts;
    for (var i = 0; i < frameFns.length; i++) {
      var f = frameFns[i];
      if (!f.active || f.active()) f.fn();
    }
    frameWatch(dt);
    if (!frameWanted()) { frameOn = false; frameLast = 0; return; }
    frameSchedule();
  }

  function frameStart() {
    if (frameOn || !frameWanted()) return;
    frameOn = true;
    frameLast = 0;
    frameSchedule();
  }

  /* 事件驱动的单次补画：暂停、拖动跳转、切页时让可见面板立刻更新一帧 */
  function frameWake() {
    if (document.hidden || document.body.classList.contains('perf-lite')) return;
    for (var i = 0; i < frameFns.length; i++) frameFns[i].fn();
    frameStart();
  }

  window.DMFrameLoop = function (fn, active) {
    var item = { fn: fn, active: active || null };
    frameFns.push(item);
    frameStart();
    return function () {
      var i = frameFns.indexOf(item);
      if (i >= 0) frameFns.splice(i, 1);
    };
  };
  window.DMFrameKick = frameStart;
  window.DMFrameWake = frameWake;
  window.DMFrameStop = frameStop;
  document.addEventListener('visibilitychange', function () {
    if (document.hidden) frameStop();
    else frameWake();
  });

  /* ------------------------------------------------------------------
     LRC 解析
     ------------------------------------------------------------------ */
  /* 增强 LRC 的行内逐字时间戳：<00:12.34>字<00:12.56>字
     有它就用真时间戳刷高亮，没有就还按整行时长估算 */
  var WORD_TAG_RE = /<(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?>/g;
  var WORD_TAG_ONCE = /<\d{1,3}:\d{1,2}(?:[.:]\d{1,3})?>/;
  /* 末字长音上限：下一行太远或没有下一行时，最后一个逐字戳最多再延 2 秒 */
  var WORD_SUSTAIN_CAP = 2000;

  function tagMs(min, sec, frac) {
    var ms = 0;
    if (frac) {
      if (frac.length === 1) ms = parseInt(frac, 10) * 100;
      else if (frac.length === 2) ms = parseInt(frac, 10) * 10;
      else ms = parseInt(frac, 10);
    }
    return parseInt(min, 10) * 60000 + parseInt(sec, 10) * 1000 + ms;
  }

  function splitWords(body, lineT) {
    if (!body || !WORD_TAG_ONCE.test(body)) return null;
    WORD_TAG_RE.lastIndex = 0;
    var parts = [];
    var m, prevEnd = 0, lastT = -1, prefix = '';
    var first = WORD_TAG_RE.exec(body);
    if (first && first.index > 0) {
      /* 第一个时间戳前面的字（QRC 常把第一个字落在括号外），补成第一段 */
      prefix = body.slice(0, first.index);
      prevEnd = first.index;
      lastT = tagMs(first[1], first[2], first[3]);
      WORD_TAG_RE.lastIndex = first.index;
    } else {
      WORD_TAG_RE.lastIndex = 0;
    }
    if (prefix) parts.push({ t: lineT || lastT, s: prefix });
    while ((m = WORD_TAG_RE.exec(body)) !== null) {
      if (lastT >= 0) {
        var seg = body.slice(prevEnd, m.index);
        if (seg) parts.push({ t: lastT, s: seg });
      }
      lastT = tagMs(m[1], m[2], m[3]);
      prevEnd = m.index + m[0].length;
    }
    if (lastT >= 0) {
      var tail = body.slice(prevEnd);
      if (tail) parts.push({ t: lastT, s: tail });
    }
    if (!parts.length) return null;
    var plain = '';
    for (var i = 0; i < parts.length; i++) plain += parts[i].s;
    /* 等间隔的逐字戳是程序按字数均分出来的（例如整行每字固定 304ms），不是真的演唱时间：
       照着它刷高亮，唱得慢的地方会跑到字前面，比整行扫光还不准。这种一律当没有字级戳。
       但剥好的纯文本必须照返：早先这里直接 return null，调用方只能继续用带 <mm:ss>
       标签的原文，标题/名单行就把时间标签显示到了界面上。 */
    if (parts.length > 3) {
      var gap = parts[1].t - parts[0].t, even = gap > 0;
      for (var k = 2; k < parts.length && even; k++) {
        if (Math.abs((parts[k].t - parts[k - 1].t) - gap) > 2) even = false;
      }
      if (even) return { w: null, text: plain };
    }
    return { w: parts, text: plain };
  }

  /* 一行唱到 ms 时该刷到百分之几：有逐字戳就按标记插值，没有就按本行实际时长线性推 */
  function lineProgress(line, nextT, ms) {
    if (!line) return { p: 0, span: 5000, w: false };
    var w = line.w;
    if (w && w.length > 1) {
      var total = 0, i;
      for (i = 0; i < w.length; i++) total += w[i].s.length;
      if (total > 0) {
        var t0 = w[0].t;
        var tEnd = w[w.length - 1].t;
        /* 行结束 = 下一行开始与「末字戳+长音上限」取小，避免长尾把末字无限拉长 */
        var lineEnd = nextT ? Math.min(nextT, tEnd + WORD_SUSTAIN_CAP) : tEnd + WORD_SUSTAIN_CAP;
        var span = Math.max(600, lineEnd - t0);
        var p = 0, acc = 0;
        if (ms >= lineEnd) p = 1;
        else if (ms > t0) {
          for (i = 0; i < w.length; i++) {
            var cur = w[i], nx = w[i + 1];
            var segEnd = nx ? nx.t : lineEnd;
            if (ms < cur.t) { p = acc / total; break; }
            if (ms < segEnd) {
              var frac = Math.max(0, Math.min(1, (ms - cur.t) / Math.max(1, segEnd - cur.t)));
              p = (acc + cur.s.length * frac) / total;
              break;
            }
            acc += cur.s.length;
          }
        }
        /* w: true = 这一行有真实字级时间戳，逐字才算数 */
        return { p: Math.max(0, Math.min(1, p)), span: span, w: true };
      }
    }
    var s0 = line.t;
    var s1 = nextT || s0 + 5000;
    var sp = Math.max(600, s1 - s0);
    /* 无字级戳：只算整行进度，w:false。逐字高亮不许拿这条去顶替——
       按行宽平均扫过去，遇到唱得慢的地方会跑到字前面，等于骗人。 */
    var pp = (ms - s0) / sp;
    if (!isFinite(pp)) pp = 0;
    return { p: Math.max(0, Math.min(1, pp)), span: sp, w: false };
  }

  window.DMLyricProgress = lineProgress;

  /* ------------------------------------------------------------------
     逐字（三个歌词区共用）
     ------------------------------------------------------------------
     只有这一行真的有字级时间戳才拆成每个字一个 span；没有就照旧整行扫光/整行高亮，
     不拿"按字宽均分"去冒充逐字——那会在唱得慢的地方提前跑到字前面。 */
  function lyricCharHtml(text) {
    var arr = Array.from(text || '');
    var out = '';
    for (var i = 0; i < arr.length; i++) {
      var c = arr[i];
      out += '<span class="lych" style="--ci:' + i + '">' + (c === ' ' ? ' ' : esc(c)) + '</span>';
    }
    return out;
  }

  /* 这一行到 ms 已经唱到第几个字（不含半个字）；没有字级戳返回 -1 */
  function sungCharsOf(line, ms) {
    var w = line && line.w;
    if (!w || w.length < 2) return -1;
    var n = 0;
    for (var i = 0; i < w.length; i++) {
      if (w[i].t <= ms) n += w[i].s.length;
      else break;
    }
    var total = Array.from(line.text || '').length;
    return Math.min(n, total);
  }

  function markChars(root, n) {
    var ch = root.querySelectorAll('.lych');
    for (var i = 0; i < ch.length; i++) {
      var on = i < n;
      if (ch[i].classList.contains('on') !== on) ch[i].classList.toggle('on', on);
    }
  }

  window.DMLyricCharHtml = lyricCharHtml;
  window.DMLyricSungOf = sungCharsOf;
  window.DMLyricMarkChars = markChars;
  /* 逐字开关：设置里选了任意一种特效就三个歌词区一起逐字 */
  window.DMLyricPerChar = function () {
    var v = document.body.dataset.pceff || 'none';
    return v !== 'none';
  };
  /* 本曲有没有真实字级时间戳：设置页据此说明逐字会不会生效 */
  window.DMLyricHasWord = function () {
    for (var i = 0; i < LYRICS.length; i++) {
      var w = LYRICS[i].w;
      if (w && w.length > 1) return true;
    }
    return false;
  };

  function parseLRC(text) {
    if (!text) return [];
    var out = [];
    var offset = 0;
    var timeRe = /\[(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?\]/g;

    String(text).split(/\r?\n/).forEach(function (raw) {
      var line = raw.trim();
      if (!line) return;

      var meta = /^\[(ti|ar|al|by|offset|re|ve):(.*)\]$/i.exec(line);
      if (meta) {
        if (meta[1].toLowerCase() === 'offset') {
          var o = parseInt(meta[2], 10);
          if (!isNaN(o)) offset = o;
        }
        return;
      }

      var times = [];
      var m;
      timeRe.lastIndex = 0;
      while ((m = timeRe.exec(line)) !== null) {
        var min = parseInt(m[1], 10);
        var sec = parseInt(m[2], 10);
        var frac = m[3] || '0';
        var ms = Math.round(parseFloat('0.' + frac) * 1000);
        if (frac.length === 1) ms = parseInt(frac, 10) * 100;
        if (frac.length === 3) ms = parseInt(frac, 10);
        times.push(min * 60000 + sec * 1000 + ms);
      }
      if (!times.length) return;

      var body = line.replace(timeRe, '').trim();
      if (!body) return;

      var wd = splitWords(body, times[0]);
      if (wd) body = wd.text;
      if (!body) return;

      times.forEach(function (t) {
        out.push({ t: t - offset, text: body, tr: null, w: wd ? wd.w : null });
      });
    });

    out.sort(function (a, b) { return a.t - b.t; });

    // 同一时间戳的第二行当译文（相差 40ms 内算同一句）
    var merged = [];
    out.forEach(function (x) {
      var last = merged[merged.length - 1];
      if (last && Math.abs(last.t - x.t) < 40) {
        if (!last.tr && last.text !== x.text) last.tr = x.text;
      } else {
        merged.push({ t: x.t, text: x.text, tr: null, w: x.w || null });
      }
    });

    // 去掉开头过快、间隔过密的无意义行（比如纯 [00:00.00] 的空行）
    return merged.filter(function (x) { return x.text; });
  }

  /* 内嵌歌词常把制作名单和「歌名 - 歌手」塞在最前面，这些行也带 [00:00.00]，
     会顶掉首屏和当前行高亮。只从头部连续剥，最多 8 行，遇到第一句真歌词就停 */
  var CREDIT_RE = /录音|录音室|录音棚|制作人|制作|发行|出版|版权|著作权|授权|许可|未经许可|翻唱|翻录|母带|混音|编曲|作词|作曲|监制|出品|统筹|策划|企划|宣发|宣推|和声|合声|配唱|人声|编辑|吉他|贝斯|键盘|弦乐|鼓|摄影|封面|设计|助理|后期|\bOP\b|\bSP\b|℗|©|^词\s*[:：]|^曲\s*[:：]|Mixing|Mastering|Produced|Composed|Arranged|Lyrics?\s*by|Written by|Engineer/i;

  function norm(s) {
    /* 空白和全/半角括号都抹掉：标签里的标题常用半角 ()，LRC 正文常用全角（），
       不统一会让开头标题匹配失败，第一行卡住后紧随的作词/作曲名单也剥不掉 */
    return String(s || '').replace(/[\s()（）]/g, '').toLowerCase();
  }

  /* 「人声编辑：刘俊杰」这类没命中关键词的署名行，靠"短标签＋冒号"兜底 */
  function looksLikeLabel(raw) {
    return raw.length <= 40 && /^[^:：]{1,10}\s*[:：]\s*\S/.test(raw);
  }

  function stripHeadMeta(list) {
    if (!list || !list.length) return list;
    var t = track() || {};
    var title = norm(t.title || t.name);
    var artist = norm(t.artist || t.author);
    var i = 0;
    /* 署名行一律挤在开头（通常 30 秒内），按时间卡比按行数卡更稳：
       制作名单有的歌能排到 20 行以上 */
    while (i < list.length && i < 30 && list[i].t < 35000) {
      var raw = list[i].text || '';
      var flat = norm(raw);
      var isCredit = CREDIT_RE.test(raw) || looksLikeLabel(raw);
      var isTitle = title && flat.indexOf(title) === 0 && flat.length <= title.length + 30;
      var isArtist = artist && flat === artist;
      if (isCredit || isTitle || isArtist) i++;
      else break;
    }
    return i === 0 ? list : list.slice(i);
  }

  /* ------------------------------------------------------------------
     DOM
     ------------------------------------------------------------------ */
  function build() {
    if (els) return els;

    var root = document.createElement('div');
    root.className = 'ly';
    root.id = 'lyricStage';
    root.innerHTML =
      '<div class="ly__aura"></div>' +
      '<div class="ly__bar">' +
      '  <button class="ly__btn ly__btn--wide" id="lyDesk" title="把歌词贴到桌面上（Ctrl+Alt+L）">' +
      '    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><rect x="3" y="5" width="18" height="4" rx="2"/><path d="M7 12h10M7 16h6"/></svg>' +
      '    <span>桌面歌词</span>' +
      '  </button>' +
      '  <button class="ly__btn" id="lyClose" title="关闭（Esc）">' +
      '    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M6 6l12 12M18 6L6 18"/></svg>' +
      '  </button>' +
      '</div>' +
      '<div class="ly__left">' +
      '  <div class="ly__cover" id="lyCover"></div>' +
      '  <div class="ly__meta"><h2 id="lyTitle">未在播放</h2><p id="lyArtist"></p></div>' +
      '</div>' +
      '<div class="ly__right">' +
      '  <div class="ly__clip"><ul class="ly__list" id="lyList"></ul></div>' +
      '</div>';
    document.body.appendChild(root);

    els = {
      root: root,
      cover: root.querySelector('#lyCover'),
      title: root.querySelector('#lyTitle'),
      artist: root.querySelector('#lyArtist'),
      clip: root.querySelector('.ly__clip'),
      list: root.querySelector('#lyList'),
      close: root.querySelector('#lyClose'),
      desk: root.querySelector('#lyDesk'),
    };

    // 对齐方式跟首页那几行共用设置（设置页里改的那三项）
    try {
      if (typeof applyLyricAlign === 'function') applyLyricAlign();
    } catch (e) {}

    els.close.addEventListener('click', function (e) {
      e.preventDefault();
      close();
    });

    if (els.desk) {
      els.desk.addEventListener('click', function (e) {
        e.preventDefault();
        try {
          if (window.chrome && chrome.webview) chrome.webview.postMessage({ cmd: 'desktop-lyric' });
        } catch (err) {}
        // 给个即时反馈：按钮亮一下，告诉用户已经在桌面上开着
        els.desk.classList.toggle('is-on');
      });
    }

    els.list.addEventListener('click', function (e) {
      var li = e.target.closest('.ly__line');
      if (!li) return;
      var i = parseInt(li.dataset.i, 10);
      if (isNaN(i) || !LYRICS[i]) return;
      /* 落点要扣掉歌词偏移：显示用的是"位置 + 偏移"，照 ln.t 跳会落到相邻行 */
      var t = Math.max(0, LYRICS[i].t - window.DMLyricOffValue());
      window.DMSeekMs(t, true);
      /* 这里必须传"位置 + 偏移"，不能把扣完偏移的 t 交给 sync：sync 内部拿它和未扣偏移的
         LYRICS[i].t 比，偏移一非零就会选到相邻那一行（看着就是多滚一排）。 */
      sync(window.DMLyricMs(), true);
    });

    return els;
  }

  // 播放条上的「桌面歌词」按钮：单击开/关桌面歌词，双击才进歌词页
  function ensureButton() {
    if (document.getElementById('lyricOpenBtn')) return;
    /* 中控组现在只有「上一 / 播放 / 下一」三个键，桌面歌词键归到右边工具区去 */
    var host =
      document.querySelector('.player__right') ||
      document.querySelector('.player__controls') ||
      document.querySelector('.player');
    if (!host) return;

    var btn = document.createElement('button');
    btn.className = 'iconbtn player__lyricbtn';
    btn.id = 'lyricOpenBtn';
    btn.type = 'button';
    btn.title = '桌面歌词（双击进歌词页）';
    btn.innerHTML =
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7">' +
      '<rect x="3" y="4.5" width="18" height="6" rx="2.2"/>' +
      '<path d="M7 14.4h10M7 18h6"/></svg>';

    // 单击延迟一点再发，这样双击不会被当成两次开关
    var clickTimer = null;
    btn.addEventListener('click', function (e) {
      e.preventDefault();
      if (clickTimer) return;
      clickTimer = setTimeout(function () {
        clickTimer = null;
        try {
          if (window.chrome && chrome.webview) chrome.webview.postMessage({ cmd: 'desktop-lyric' });
        } catch (err) {}
      }, 230);
    });
    btn.addEventListener('dblclick', function (e) {
      e.preventDefault();
      if (clickTimer) { clearTimeout(clickTimer); clickTimer = null; }
      isOpen ? close() : open();
    });

    /* 插到工具区最前面，别跑到音量后面去 */
    if (host.firstElementChild) host.insertBefore(btn, host.firstElementChild);
    else host.appendChild(btn);
    els = els || {};
    els.btn = btn;
  }

  /* ------------------------------------------------------------------
     当前曲目与时间
     ------------------------------------------------------------------ */
  function track() {
    try {
      if (typeof state === 'object' && state) {
        if (state.current) return state.current;
        if (state.track) return state.track;
      }
    } catch (e) {}
    return null;
  }

  // 从播放条的 "0:19" / "1:48" 里读时间（最稳，不依赖内部变量单位）
  function readTimes() {
    var scope = document.querySelector('.player');
    if (!scope) return null;
    var walker = document.createTreeWalker(scope, NodeFilter.SHOW_TEXT, null);
    var cur = null, dur = null, n;
    while ((n = walker.nextNode())) {
      var s = (n.nodeValue || '').trim();
      var m = /^(\d{1,3}):(\d{2})$/.exec(s);
      if (!m) continue;
      var v = parseInt(m[1], 10) * 60000 + parseInt(m[2], 10) * 1000;
      if (cur === null) cur = v;
      else if (dur === null) dur = v;
      else break;
    }
    if (cur === null) return null;
    return { cur: cur, dur: dur };
  }

  function posMs() {
    // 1) 内部变量（存在且像毫秒就直接用）
    try {
      if (typeof state === 'object' && state) {
        var p = state.positionMs != null ? state.positionMs : (state.posMs != null ? state.posMs : state.pos);
        if (typeof p === 'number' && p >= 0) {
          /* 宿主每 120ms 推一次，中间按墙钟往前推，免得逐字高亮总落后一截；
             DMLyricMs 还含用户校准的歌词偏移 */
          if (typeof window.DMLyricMs === 'function') return window.DMLyricMs();
          return (typeof window.DMPosMs === 'function') ? window.DMPosMs() : p;
        }
      }
    } catch (e) {}
    // 2) 读 UI 文本
    var t = readTimes();
    return t ? t.cur : 0;
  }

  /* ------------------------------------------------------------------
     渲染
     ------------------------------------------------------------------ */
  var lastHeader = '';
  function setHeader(t) {
    if (!els) return;
    var title = (t && (t.title || t.name)) || '未在播放';
    var artist = (t && (t.artist || t.author)) || '';
    var cover = (t && (t.cover || t.coverUrl)) || (typeof lastCover === 'string' ? lastCover : '');
    if (!cover) {
      var img = document.querySelector('.player img, .player__cover img');
      if (img) cover = img.currentSrc || img.src || '';
    }
    var sig = title + '\u0001' + artist + '\u0001' + cover;
    if (sig === lastHeader) return;   // 没变化就不碰 DOM，避免每 250ms 触发样式重算
    lastHeader = sig;
    els.title.textContent = title;
    els.artist.textContent = artist;
    els.cover.style.backgroundImage = cover ? 'url("' + cover + '")' : '';
    // 没封面时用应用 logo 占位（样式在 lyrics.css 里）
    els.cover.classList.toggle('ly__cover--empty', !cover);
  }

  function paintList() {
    if (!els) return;
    curIdx = -1;
    lastTy = '';
    if (!LYRICS.length) {
      els.list.innerHTML =
        '<li class="ly__empty"><b>还没有歌词</b><span>把同名 .lrc 放到歌曲旁边，再重开这首歌就会自动读。</span></li>';
      els.list.style.transform = 'translate3d(0,0,0)';
      return;
    }
    var pcOn = (typeof window.DMLyricPerChar === 'function') && window.DMLyricPerChar();
    var html = LYRICS.map(function (x, i) {
      var pc = pcOn && x.w && x.w.length > 1 && typeof window.DMLyricCharHtml === 'function';
      return (
        '<li class="ly__line is-future' + (pc ? ' is-pc' : '') + '" data-i="' + i + '">' +
        '<span class="ly__txt">' + (pc ? window.DMLyricCharHtml(x.text) : esc(x.text)) + '</span>' +
        (x.tr ? '<span class="ly__tr">' + esc(x.tr) + '</span>' : '') +
        '</li>'
      );
    }).join('');
    els.list.innerHTML = html;
  }

  function esc(s) {
    return String(s).replace(/[&<>"]/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c];
    });
  }

  function sync(ms, force) {
    if (!els || !LYRICS.length) return;

    var idx = -1;
    for (var i = 0; i < LYRICS.length; i++) {
      if (LYRICS[i].t <= ms) idx = i;
      else break;
    }

    /* 逐词扫描 + 长音：这两件事每次 tick 都要做，所以放在"行没变就 return"之前 */
    var curLi = els.list.querySelector('.ly__line.is-on');
    if (curLi && idx >= 0 && LYRICS[idx]) {
      var nextT = LYRICS[idx + 1] ? LYRICS[idx + 1].t : 0;
      var pr = lineProgress(LYRICS[idx], nextT, ms);
      if (curLi.classList.contains('is-pc')) {
        delete curLi.dataset.k;
        if (typeof window.DMLyricSungOf === 'function') {
          var sung = window.DMLyricSungOf(LYRICS[idx], ms);
          if (sung >= 0) window.DMLyricMarkChars(curLi, sung);
        }
      } else if (pr.w) {
        curLi.dataset.k = '1';
        curLi.style.setProperty('--p', pr.p.toFixed(3));
      } else {
        /* 只有整句时间戳：不点逐字，整句高亮 */
        delete curLi.dataset.k;
      }
      /* 行时长 ≥4 秒且扫光已落到末字，辉光才开始呼吸，扫的过程中不抢戏 */
      if (pr.span >= 4000 && pr.p >= 1) curLi.classList.add('is-long');
      else curLi.classList.remove('is-long');
    }

    if (idx === curIdx && !force) return;
    var prevIdx = curIdx;
    curIdx = idx;

    var items = els.list.children;
    for (var k = 0; k < items.length; k++) {
      var li = items[k];
      if (!li || !li.classList) continue;
      li.classList.remove('is-on', 'is-past', 'is-future');
      if (k === idx) li.classList.add('is-on');
      else if (k < idx) li.classList.add('is-past');
      else li.classList.add('is-future');
    }

    var on = items[idx];
    if (on && els.clip) {
      var y = on.offsetTop + on.offsetHeight / 2 - els.clip.clientHeight / 2;
      var ty = 'translate3d(0,' + (-Math.max(0, y)) + 'px,0)';
      if (ty !== lastTy) {
        /* 一次跨两行以上就是跳转（拖进度条、点歌词），不要走那 520ms 的滑动动画：
           动画期间画面上还是旧位置那几句，听着就是"歌词跟不上"，等它滑完已经过了一两句。
           正常逐行推进照旧用动画，滑起来才顺。 */
        var jump = prevIdx < 0 || Math.abs(idx - prevIdx) > 1;
        if (jump) els.list.style.transition = 'none';
        lastTy = ty;
        els.list.style.transform = ty;
        if (jump) {
          void els.list.offsetHeight;   // 强制重排，让这一步位移立刻落地
          els.list.style.transition = '';
        }
      }
    }

    /* 兜底：布局还没算完时（刚重建 DOM、抽屉刚打开）上面读到的 offsetTop 全是 0，位移算歪，
       表现就是"歌词整块错位、正在唱的那句在屏幕外"。这里按真实几何再校一次。 */
    if (on && els.clip) {
      var vr = els.clip.getBoundingClientRect(), lr = on.getBoundingClientRect();
      if (lr.top < vr.top + 4 || lr.bottom > vr.bottom - 4) {
        var my = on.offsetTop + on.offsetHeight / 2 - els.clip.clientHeight / 2;
        lastTy = 'translate3d(0,' + (-Math.max(0, my)) + 'px,0)';
        els.list.style.transition = 'none';
        els.list.style.transform = lastTy;
        void els.list.offsetHeight;
        els.list.style.transition = '';
      }
    }
  }

  /* ------------------------------------------------------------------
     歌词来源
     ------------------------------------------------------------------ */
  function trackKey(t) {
    if (!t) return '';
    return (t.path || t.file || '') + '|' + (t.title || '');
  }

  function requestLyric(t) {
    if (!t) return;
    var p = t.path || t.file;
    if (!p) return;
    try {
      if (window.chrome && chrome.webview) {
        chrome.webview.postMessage({ cmd: 'lyric', path: p });
      }
    } catch (e) {}
  }

  function applyLyricText(text, path) {
    var parsed = parseLRC(text);
    if (!parsed.length) {
      // 有可能是纯文本歌词（没有时间轴）：按行均分，至少能看
      var raw = String(text || '')
        .split(/\r?\n/)
        .map(function (s) { return s.trim(); })
        .filter(Boolean);
      if (raw.length) {
        parsed = raw.map(function (line, i) {
          return { t: i * 4000, text: line, tr: null };
        });
      }
    }
    LYRICS = stripHeadMeta(parsed);
    paintList();
    curIdx = -1;
    if (isOpen) sync(posMs(), true);
    try { if (window.DMFrameWake) window.DMFrameWake(); } catch (e) {}
  }

  function isPlayingNow() {
    try { return !!(typeof state === 'object' && state && (state.playing || state.isPlaying)); }
    catch (e) { return false; }
  }

  /* ------------------------------------------------------------------
     开关
     ------------------------------------------------------------------ */
  function open() {
    build();
    ensureButton();
    isOpen = true;
    els.root.classList.add('is-open');
    document.body.style.overflow = 'hidden';

    var t = track();
    setHeader(t);
    var key = trackKey(t);
    if (key && key !== lastKey) {
      var isFirst = !lastKey;
      lastKey = key;
      // 首次打开时如果外部已经灌过歌词（Lyrics.load），别把它清掉
      if (!isFirst) LYRICS = [];
      paintList();
      if (t && typeof t.lyric === 'string') applyLyricText(t.lyric);
    }
    // 只要手上还没有歌词，就向宿主要一次（不能只在「切歌」时才要）
    if (!LYRICS.length) {
      paintList();
      requestLyric(t);
    }
    sync(posMs(), true);
    els.root.classList.toggle('is-playing', isPlayingNow());

    if (timer) timer();
    timer = window.DMFrameLoop(function () {
      if (!isOpen) return;
      /* 省电档：主窗口收起来了，全屏歌词跟着停刷，回来时帧循环还在，自然恢复 */
      if (document.body.classList.contains('perf-lite')) return;
      var tt = track();
      setHeader(tt);
      sync(posMs());
      els.root.classList.toggle('is-playing', isPlayingNow());
    }, function () { return isOpen && isPlayingNow(); });
  }

  function close() {
    if (!els) return;
    isOpen = false;
    els.root.classList.remove('is-open');
    document.body.style.overflow = '';
    if (timer) { timer(); timer = null; }
    try { if (window.DMFrameWake) window.DMFrameWake(); } catch (e) {}
  }

  /* ------------------------------------------------------------------
     宿主消息
     ------------------------------------------------------------------ */
  function hookHost() {
    if (!(window.chrome && chrome.webview && chrome.webview.addEventListener)) return;
    chrome.webview.addEventListener('message', function (e) {
      var d = e.data;
      if (typeof d === 'string') {
        try { d = JSON.parse(d); } catch (err) { return; }
      }
      if (!d || typeof d !== 'object') return;
      if (d.type === 'lyric' && typeof d.text === 'string') {
        applyLyricText(d.text, d.path);
      }
      // 宿主告诉我们桌面歌词开还是关：按钮跟着亮/灭，不靠本地瞎猜
      if (d.type === 'desktop-lyric') {
        var db = document.getElementById('lyricOpenBtn');
        if (db) db.classList.toggle('is-on', !!d.on);
      }
      if (d.type === 'track' || d.type === 'state') {
        // 切歌后清空，等新的 lyric 消息
        var t = track();
        var key = trackKey(t);
        if (key && key !== lastKey) {
          lastKey = key;
          LYRICS = [];
          curIdx = -1;
          if (isOpen) {
            setHeader(t);
            paintList();
            requestLyric(t);
          }
        }
      }
    });
  }

  /* ------------------------------------------------------------------
     启动
     ------------------------------------------------------------------ */
  function boot() {
    build();
    paintList();
    ensureButton();
    hookHost();

    // 播放条可能被重绘，MutationObserver 兜底
    var mo = new MutationObserver(function () {
      if (!document.getElementById('lyricOpenBtn')) ensureButton();
    });
    mo.observe(document.body, { childList: true, subtree: true });

    document.addEventListener('keydown', function (e) {
      if (e.key === 'Escape' && isOpen) {
        e.preventDefault();
        close();
      }
    });
  }

  /* 设置里换逐字特效：整份列表要按"要不要拆字"重建一次 */
  document.addEventListener('dm:pceff', function () {
    if (!els) return;
    paintList();
    curIdx = -1;
    if (isOpen) sync(posMs(), true);
  });

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
  else boot();

  window.Lyrics = {
    open: open,
    close: close,
    toggle: function () { isOpen ? close() : open(); },
    load: function (text) { applyLyricText(text); return LYRICS.length; },
    parse: parseLRC,
    lines: function () { return LYRICS; },
    count: function () { return LYRICS.length; },
    index: function () { return curIdx; },
  };
})();