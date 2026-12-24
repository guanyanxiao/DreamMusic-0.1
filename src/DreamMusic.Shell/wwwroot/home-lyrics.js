/* 首页中间那几行歌词：自己跟播放进度算当前行，不依赖全屏播放页是否打开 */
(function () {
  var box = null;
  var list = null;
  var lastKey = '';
  var lastEf = '';
  var askedPath = '';
  var WIN = 5;   /* 显示 5 行，当前行在中间 */

  function esc(s) {
    return String(s).replace(/[&<>"]/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c];
    });
  }

  /* state 是 app.js 的顶层变量，跨脚本可见；TDZ 期间取值会抛，兜住 */
  function posMs() {
    try {
      if (typeof state === 'object' && state) {
        var p = state.positionMs;
        if (typeof p === 'number' && p >= 0) {
          if (typeof window.DMLyricMs === 'function') return window.DMLyricMs();
          return (typeof window.DMPosMs === 'function') ? window.DMPosMs() : p;
        }
      }
    } catch (e) {}
    return 0;
  }

  function curTrack() {
    try {
      if (typeof state === 'object' && state) return state.track || null;
    } catch (e) {}
    return null;
  }

  /* 这首歌还没拿过歌词就主动向宿主要一次 */
  function askLyric(t) {
    var p = t && (t.path || t.file);
    if (!p || p === askedPath) return;
    askedPath = p;
    try {
      if (window.chrome && chrome.webview) chrome.webview.postMessage({ cmd: 'lyric', path: p });
    } catch (e) {}
  }

  /* 一行歌词太长时：先按比例缩字号（有下限），缩到底还放不下就让它折两行。
     宁可这行不高一点，也不能把字截掉——用户看不出那是"还有半句"。 */
  function fitRows() {
    if (!list) return;
    var rows = list.querySelectorAll('.hlyric__row');
    if (!rows.length) return;
    var box = list.clientWidth;
    if (!box) return;

    /* 设置里的「歌词字号」倍率：字号随它放大，缩字的下限也得跟着放大，
       否则调大字号后长句仍被压回原来的最小尺寸，看起来像没生效 */
    var lyrScale = parseFloat(getComputedStyle(document.body).getPropertyValue('--lyr-scale')) || 1;

    for (var i = 0; i < rows.length; i++) {
      var r = rows[i];
      r.style.fontSize = '';
      r.classList.remove('is-wrap');

      var isCur = r.classList.contains('is-cur');
      var base = parseFloat(getComputedStyle(r).fontSize) || (isCur ? 17 : 14.5);
      var min = (isCur ? 12 : 10.5) * lyrScale;

      var need = r.scrollWidth;
      if (need <= box) continue;

      var size = Math.max(min, base * (box / need) * 0.985);
      r.style.fontSize = size.toFixed(2) + 'px';

      /* 字体度量不是线性的，量一次多半还差一点点，再补一枪 */
      need = r.scrollWidth;
      if (need > box) {
        size = Math.max(min, size * (box / need) * 0.985);
        r.style.fontSize = size.toFixed(2) + 'px';
      }

      /* 缩到下限还是超出：这行折两行，字号取"下限～原始"之间的八成，
         既不显得比别的行小太多，也不至于一折就吃掉三四行高度 */
      if (r.scrollWidth > box + 1) {
        r.style.fontSize = Math.max(min, base * 0.82).toFixed(2) + 'px';
        r.classList.add('is-wrap');
      }
    }
  }

  /* 逐词扫描：把这一行的时间跨度换算成 0→1 的进度，写到当前行的 --p 上，
   样式那边用 background-clip 刷出一道从左到右的高亮。
   每 200ms 调一次，只改一个 CSS 变量，不重建 DOM。 */
  function perChar() {
    return typeof window.DMLyricPerChar === 'function' ? window.DMLyricPerChar() : false;
  }

  function sweep(lines, idx, ms) {
    if (!list) return;
    var row = list.querySelector('.hlyric__row.is-cur');
    if (!row || idx < 0 || !lines[idx]) return;

    /* 有逐字时间戳就按字数推进，没有才退回按整行时长线性推 */
    var nextT = lines[idx + 1] ? lines[idx + 1].t : 0;
    var pr;
    if (typeof window.DMLyricProgress === 'function') {
      pr = window.DMLyricProgress(lines[idx], nextT, ms);
    } else {
      var t0 = lines[idx].t;
      var t1 = nextT || t0 + 5000;
      var span = Math.max(600, t1 - t0);
      pr = { p: Math.max(0, Math.min(1, (ms - t0) / span)), span: span };
    }
    if (row.classList.contains('is-pc')) {
      /* 逐字特效：按字点亮，不再挂扫光 */
      delete row.dataset.k;
      if (typeof window.DMLyricSungOf === 'function') {
        var sung = window.DMLyricSungOf(lines[idx], ms);
        if (sung >= 0) window.DMLyricMarkChars(row, sung);
      }
    } else if (pr.w) {
      row.dataset.k = '1';
      row.style.setProperty('--p', (isFinite(pr.p) ? pr.p : 0).toFixed(3));
    } else {
      /* 只有整句时间戳：不点逐字 */
      delete row.dataset.k;
    }
    /* 长音：一行唱得超过 4 秒且扫光落到末字，才给它一层呼吸光 */
    if (pr.span >= 4000 && pr.p >= 1) row.classList.add('is-long');
    else row.classList.remove('is-long');
  }

  function pageShown() {
    var page = document.getElementById('pageHome');
    if (!page || page.hidden) return false;
    var np = document.getElementById('nowPlaying');
    if (np && !np.hidden) return false;
    var stage = document.getElementById('lyricStage');
    return !(stage && stage.classList.contains('is-open'));
  }

  function wantsFrame() {
    if (!pageShown()) return false;
    try { return !!(typeof state === 'object' && state && state.playing); } catch (e) { return false; }
  }

  function paint() {
    if (!box || !list) return;
    if (!pageShown()) return;
    /* 省电档：主窗口收起来了，首页歌词这一列不用跟着时间重排 */
    if (document.body.classList.contains('perf-lite')) return;
    var L = window.Lyrics;
    if (!L || typeof L.lines !== 'function') return;

    var t = curTrack();
    if (t) askLyric(t);

    var lines = L.lines() || [];
    if (!lines.length && !t) { /* 没歌也没词，下面统一走空态 */ }

    var ms = posMs();
    var idx = -1;
    for (var i = 0; i < lines.length; i++) {
      if (lines[i].t <= ms) idx = i;
      else break;
    }

    /* 先刷扫描进度：这一步每 200ms 都要跑，不能跟着下面那个"内容没变就跳过"一起被跳过 */
    sweep(lines, idx, ms);

    var efNow = perChar() ? '1' : '0';
    if (efNow !== lastEf) { lastEf = efNow; lastKey = ''; }
    /* 指纹要带内容：两首歌行数一样时只比长度会漏刷新 */
    var key = lines.length + '|' + idx + '|' + (lines.length ? lines[0].text + '#' + lines[lines.length - 1].text : '');
    if (key === lastKey) return;
    lastKey = key;

    if (!lines.length) {
      list.innerHTML = '<div class="hlyric__empty">暂无歌词</div>';
      return;
    }

    var half = Math.floor(WIN / 2);
    var start = Math.max(0, Math.min(idx - half, lines.length - WIN));
    var end = Math.min(lines.length, start + WIN);
    if (end <= start) { start = 0; end = Math.min(lines.length, WIN); }

    var html = '';
    for (var k = start; k < end; k++) {
      var cls = 'hlyric__row';
      if (k === idx) cls += ' is-cur';
      else if (Math.abs(k - idx) === 1) cls += ' is-near';
      var inner = esc(lines[k].text);
      if (k === idx && perChar() && typeof window.DMLyricCharHtml === 'function' &&
          lines[k].w && lines[k].w.length > 1) {
        cls += ' is-pc';
        inner = window.DMLyricCharHtml(lines[k].text);
      }
      html += '<div class="' + cls + '" data-i="' + k + '">' + inner + '</div>';
    }
    list.innerHTML = html;
    fitRows();
  }

  function boot() {
    box = document.getElementById('homeLyrics');
    list = document.getElementById('hlyricList');
    if (!box || !list) return;

    window.DMFrameLoop(paint, wantsFrame);
    paint();

    /* 窗口改宽改窄、切换歌词对齐，可用宽度都变了，要重新量一遍字号 */
    window.addEventListener('resize', function () { lastKey = ''; paint(); });
    if (window.ResizeObserver) {
      try { new ResizeObserver(function () { fitRows(); }).observe(list); } catch (e) {}
    }
    document.addEventListener('dm:lyric-align', function () { fitRows(); });
    document.addEventListener('dm:lyric-scale', function () { lastKey = ''; paint(); });

    /* 点具体某一句 = 跳到那句；点空白处 = 进全屏播放页 */
    box.addEventListener('click', function (e) {
      var row = e.target.closest ? e.target.closest('.hlyric__row[data-i]') : null;
      if (row) {
        var L = window.Lyrics;
        var all = (L && typeof L.lines === 'function') ? (L.lines() || []) : [];
        var ln = all[parseInt(row.getAttribute('data-i'), 10)];
        if (ln && typeof ln.t === 'number') {
          /* 扣掉歌词偏移再跳，并让宿主重建输出链（flush），否则声音会先照旧唱一段 */
          window.DMSeekMs(Math.max(0, ln.t - window.DMLyricOffValue()), true);
          return;
        }
      }
      if (window.Lyrics && typeof window.Lyrics.open === 'function') window.Lyrics.open();
    });
  }

  window.DMHomeLyric = { paint: paint, reset: function () { lastKey = ''; paint(); } };

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
  else boot();
})();