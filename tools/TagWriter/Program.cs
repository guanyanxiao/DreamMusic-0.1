using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Security.Cryptography;
using System.Text;
using System.Text.Encodings.Web;
using System.Text.Json;

namespace TagWriter
{
    /// <summary>
    /// 歌词写入工具 · 零第三方依赖版
    /// FLAC 走 VORBIS_COMMENT（元数据块链重排），MP3 走 ID3v2 USLT 帧，
    /// 两套读写都是按公开格式规范逐字节自写，不引用任何标签库。
    /// </summary>
    internal static class Program
    {
        static readonly string MusicRoot = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.MyMusic), "Music");
        static readonly string RepoRoot = Path.GetFullPath(Path.Combine(AppContext.BaseDirectory, "..", "..", "..", "..", ".."));
        static readonly string LibJson = Path.Combine(RepoRoot, "tools", "wordlrc", "library.json");
        static readonly string OutDir = Path.Combine(RepoRoot, "tools", "TagWriter");

        static string _libPath = LibJson;

        static string WordDir => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "DreamMusic", "wordlrc");
        static string BakDir => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "DreamMusic", "tagbak");

        static int Main(string[] args)
        {
            Console.OutputEncoding = Encoding.UTF8;
            Encoding.RegisterProvider(CodePagesEncodingProvider.Instance);

            if (args.Contains("--index")) return DoIndex();

            var libArg = GetArg(args, "--lib");
            if (!string.IsNullOrEmpty(libArg)) _libPath = libArg;

            bool dry = args.Contains("--dry-run");
            bool restore = args.Contains("--restore");
            bool audit = args.Contains("--audit");
            string only = GetArg(args, "--only");
            int limit = int.TryParse(GetArg(args, "--limit"), out var lim) ? lim : int.MaxValue;
            int hashSample = int.TryParse(GetArg(args, "--hash-sample"), out var hs) ? hs : 3;

            Directory.CreateDirectory(BakDir);
            Directory.CreateDirectory(OutDir);

            var entries = LoadLibrary();
            Console.WriteLine($"library: {entries.Count} 首    wordlrc: {Directory.GetFiles(WordDir, "*.lrc").Length} 份    mode: {(restore ? "RESTORE" : dry ? "DRY-RUN" : audit ? "AUDIT" : "WRITE")}");
            Console.WriteLine(new string('-', 78));

            var records = new List<Rec>();
            var swAll = Stopwatch.StartNew();
            int done = 0, ok = 0, skip = 0, fail = 0;

            foreach (var e in entries)
            {
                if (only != null && e.rel.IndexOf(only, StringComparison.OrdinalIgnoreCase) < 0) continue;
                if (done >= limit) break;
                done++;

                var sw = Stopwatch.StartNew();
                var r = new Rec { rel = e.rel, path = e.path, key = KeyOf(e.path) };
                try
                {
                    if (!File.Exists(e.path)) { r.status = "failed"; r.reason = "audio-missing"; }
                    else if (restore) DoRestore(e, r);
                    else if (audit) DoAudit(e, r);
                    else DoWrite(e, r, dry, hashSample > 0 && ok < hashSample);
                }
                catch (Exception ex)
                {
                    r.status = "failed";
                    r.reason = (r.reason == null ? "" : r.reason + " | ") + ex.GetType().Name + ": " + ex.Message;
                }
                sw.Stop();
                r.ms = sw.ElapsedMilliseconds;

                if (r.status == "ok") ok++;
                else if (r.status == "skipped") skip++;
                else fail++;

                Console.WriteLine($"[{done,3}] {r.status,-7} {r.rel}" + (r.reason != null ? "   << " + r.reason : ""));
                records.Add(r);
            }

            swAll.Stop();
            var summary = new
            {
                when = DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss"),
                mode = restore ? "restore" : audit ? "audit" : dry ? "dry-run" : "write",
                engine = "self-written (no TagLibSharp)",
                total = records.Count,
                ok,
                skipped = skip,
                failed = fail,
                seconds = Math.Round(swAll.Elapsed.TotalSeconds, 1),
                items = records
            };
            var jsonPath = Path.Combine(OutDir, restore ? "restore-report.json" : audit ? "audit.json" : "report.json");
            WriteJson(jsonPath, summary);

            Console.WriteLine(new string('-', 78));
            Console.WriteLine($"ok={ok}  skipped={skip}  failed={fail}  用时 {swAll.Elapsed.TotalSeconds:F1}s");
            Console.WriteLine("报告: " + jsonPath);
            return fail == 0 ? 0 : 1;
        }

        // ---------- 写入 ----------

        static void DoWrite(Entry e, Rec r, bool dry, bool doHash)
        {
            var lrcPath = Path.Combine(WordDir, r.key + ".lrc");
            if (!File.Exists(lrcPath)) { r.status = "skipped"; r.reason = "no-wordlrc"; return; }

            string text = ReadTextSmart(lrcPath);
            r.newLen = text.Length;
            if (text.Length < 20 || text.IndexOf('<') < 0 || text.IndexOf("[0") < 0)
            {
                r.status = "skipped"; r.reason = "wordlrc-invalid"; return;
            }

            var f = AudioFile.Open(e.path);
            r.fmt = f.Format;
            r.dur = f.Duration.ToString("F2", CultureInfo.InvariantCulture);
            r.sampleRate = f.SampleRate;
            r.sizeBefore = new FileInfo(e.path).Length;

            var oldTag = f.GetLyric();
            r.hadOld = !string.IsNullOrEmpty(oldTag);
            r.oldLen = oldTag == null ? 0 : oldTag.Length;
            r.oldIsWord = oldTag != null && oldTag.IndexOf('<') >= 0 && oldTag.IndexOf("[0") >= 0;

            // 原始歌词留档，只存第一次
            var bakPath = Path.Combine(BakDir, r.key + ".json");
            if (!File.Exists(bakPath))
            {
                var bak = new
                {
                    path = e.path,
                    rel = e.rel,
                    key = r.key,
                    written = DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss"),
                    lyrics = oldTag,
                    unsyncedlyrics = f.GetField("UNSYNCEDLYRICS"),
                    syncedlyrics = f.GetField("SYNCEDLYRICS")
                };
                WriteJson(bakPath, bak);
                r.bak = true;
            }

            if (doHash)
            {
                var pre = f.AudioHash();
                r.audioBytesBefore = pre.bytes;
                r.audioShaBefore = pre.sha;
            }

            if (dry) { r.status = "ok"; r.reason = "dry-run"; return; }

            f.SetLyric(text);
            f.Save();

            // 四项校验：读回一致 / 时长不漂 / 采样率不变 / 音频帧字节完全一致
            var v = AudioFile.Open(e.path);
            r.sizeAfter = new FileInfo(e.path).Length;

            var back = v.GetLyric();
            if (string.IsNullOrEmpty(back)) { r.status = "failed"; r.reason = "readback-empty"; return; }
            if (back.TrimEnd('\r', '\n') != text.TrimEnd('\r', '\n')) { r.status = "failed"; r.reason = "readback-mismatch"; return; }
            if (f.Duration > 0 && Math.Abs(v.Duration - f.Duration) > 0.05) { r.status = "failed"; r.reason = "duration-drift"; return; }
            if (v.SampleRate != 0 && f.SampleRate != 0 && v.SampleRate != f.SampleRate) { r.status = "failed"; r.reason = "samplerate-drift"; return; }

            if (doHash)
            {
                var post = v.AudioHash();
                r.audioBytesAfter = post.bytes;
                r.audioShaAfter = post.sha;
                if (post.sha != r.audioShaBefore || post.bytes != r.audioBytesBefore)
                {
                    r.status = "failed"; r.reason = "audio-hash-mismatch"; return;
                }
                r.hashOk = true;
            }
            r.status = "ok";
        }

        static void DoRestore(Entry e, Rec r)
        {
            var bakPath = Path.Combine(BakDir, r.key + ".json");
            if (!File.Exists(bakPath)) { r.status = "skipped"; r.reason = "no-backup"; return; }

            using var doc = JsonDocument.Parse(ReadTextSmart(bakPath));
            var root = doc.RootElement;
            string old = root.TryGetProperty("lyrics", out var lp) && lp.ValueKind == JsonValueKind.String ? lp.GetString() : null;
            string uns = root.TryGetProperty("unsyncedlyrics", out var up) && up.ValueKind == JsonValueKind.String ? up.GetString() : null;

            var f = AudioFile.Open(e.path);
            r.fmt = f.Format;
            r.sizeBefore = new FileInfo(e.path).Length;
            f.SetLyric(old);
            if (!string.IsNullOrEmpty(uns)) f.SetField("UNSYNCEDLYRICS", uns);
            f.Save();
            r.sizeAfter = new FileInfo(e.path).Length;
            r.status = "ok";
            r.reason = "restored";
        }

        static void DoAudit(Entry e, Rec r)
        {
            var lrcPath = Path.Combine(WordDir, r.key + ".lrc");
            bool hasLrc = File.Exists(lrcPath);

            var f = AudioFile.Open(e.path);
            r.fmt = f.Format;
            r.dur = f.Duration.ToString("F2", CultureInfo.InvariantCulture);
            r.sampleRate = f.SampleRate;
            r.sizeBefore = new FileInfo(e.path).Length;

            var tag = f.GetLyric();
            r.hadOld = !string.IsNullOrEmpty(tag);
            r.oldLen = tag == null ? 0 : tag.Length;
            r.oldIsWord = tag != null && tag.IndexOf('<') >= 0 && tag.IndexOf("[0") >= 0;

            if (!hasLrc)
            {
                r.status = "skipped";
                r.reason = r.hadOld ? "no-wordlrc(kept-old-tag)" : "no-wordlrc(no-tag)";
                return;
            }
            if (!r.oldIsWord) { r.status = "failed"; r.reason = "tag-not-wordlevel"; return; }
            r.newLen = tag.Length;
            r.status = "ok";
            r.reason = "word-tag-ok";
        }

        // ---------- 建索引（替代 index_library.py / mutagen） ----------

        static int DoIndex()
        {
            var files = Directory.EnumerateFiles(MusicRoot, "*.*", SearchOption.AllDirectories)
                .Where(p => p.EndsWith(".flac", StringComparison.OrdinalIgnoreCase)
                         || p.EndsWith(".mp3", StringComparison.OrdinalIgnoreCase))
                .OrderBy(p => p, StringComparer.OrdinalIgnoreCase)
                .ToList();

            if (File.Exists(_libPath) && !File.Exists(_libPath + ".bak"))
                File.Copy(_libPath, _libPath + ".bak");

            var list = new List<object>();
            int bad = 0;
            foreach (var p in files)
            {
                try
                {
                    var f = AudioFile.Open(p);
                    var rel = Path.GetRelativePath(MusicRoot, p);
                    var stem = Path.GetFileNameWithoutExtension(p);
                    var title = f.GetField("TITLE");
                    list.Add(new
                    {
                        path = p,
                        rel,
                        stem,
                        title = string.IsNullOrWhiteSpace(title) ? stem : title.Trim(),
                        artist = (f.GetField("ARTIST") ?? "").Trim(),
                        album = (f.GetField("ALBUM") ?? "").Trim(),
                        dur = Math.Round(f.Duration, 2)
                    });
                }
                catch (Exception ex)
                {
                    bad++;
                    Console.WriteLine($"skip {Path.GetFileName(p)}  << {ex.GetType().Name}: {ex.Message}");
                }
            }

            WriteJson(_libPath, list);
            Console.WriteLine($"index: {list.Count} 首写入 {_libPath}（跳过 {bad}）");
            return bad == 0 ? 0 : 2;
        }

        // ---------- 通用 ----------

        static void WriteJson(string path, object o)
        {
            File.WriteAllText(path, JsonSerializer.Serialize(o, new JsonSerializerOptions
            {
                WriteIndented = true,
                Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping
            }), new UTF8Encoding(true));
        }

        static string ReadTextSmart(string path)
        {
            var bytes = File.ReadAllBytes(path);
            int off = 0;
            if (bytes.Length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF) off = 3;
            try
            {
                return new UTF8Encoding(false, true).GetString(bytes, off, bytes.Length - off);
            }
            catch
            {
                return Encoding.GetEncoding(936).GetString(bytes);
            }
        }

        static string KeyOf(string path)
        {
            var h = SHA1.HashData(Encoding.UTF8.GetBytes(path.ToLowerInvariant()));
            return Convert.ToHexString(h).ToLowerInvariant().Substring(0, 16);
        }

        static string GetArg(string[] args, string name)
        {
            for (int i = 0; i < args.Length - 1; i++)
                if (args[i] == name) return args[i + 1];
            return null;
        }

        static List<Entry> LoadLibrary()
        {
            var list = new List<Entry>();
            using var doc = JsonDocument.Parse(ReadTextSmart(_libPath));
            foreach (var el in doc.RootElement.EnumerateArray())
            {
                list.Add(new Entry
                {
                    path = el.GetProperty("path").GetString(),
                    rel = el.GetProperty("rel").GetString()
                });
            }
            return list;
        }

        class Entry { public string path; public string rel; }

        class Rec
        {
            public string rel { get; set; }
            public string path { get; set; }
            public string key { get; set; }
            public string status { get; set; }
            public string reason { get; set; }
            public string fmt { get; set; }
            public string dur { get; set; }
            public int sampleRate { get; set; }
            public bool hadOld { get; set; }
            public bool oldIsWord { get; set; }
            public int oldLen { get; set; }
            public int newLen { get; set; }
            public bool bak { get; set; }
            public long sizeBefore { get; set; }
            public long sizeAfter { get; set; }
            public long audioBytesBefore { get; set; }
            public long audioBytesAfter { get; set; }
            public string audioShaBefore { get; set; }
            public string audioShaAfter { get; set; }
            public bool? hashOk { get; set; }
            public long ms { get; set; }
        }

        // ==================================================================
        //  音频标签：自写实现
        // ==================================================================

        abstract class AudioFile
        {
            public abstract string Format { get; }
            public abstract int SampleRate { get; }
            public abstract double Duration { get; }

            public abstract string GetLyric();
            public abstract string GetField(string key);      // TITLE / ARTIST / ALBUM / UNSYNCEDLYRICS …
            public abstract void SetLyric(string text);
            public abstract void SetField(string key, string value);
            public abstract void Save();
            public abstract (long bytes, string sha) AudioHash();

            public static AudioFile Open(string path)
            {
                using var fs = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 16);
                var head = new byte[10];
                int n = fs.Read(head, 0, head.Length);
                if (n >= 4 && head[0] == 'f' && head[1] == 'L' && head[2] == 'a' && head[3] == 'C')
                    return new FlacAudio(path);
                if (n >= 3 && head[0] == 'I' && head[1] == 'D' && head[2] == '3')
                    return new Mp3Audio(path);
                if (n >= 2 && head[0] == 0xFF && (head[1] & 0xE0) == 0xE0)
                    return new Mp3Audio(path);
                throw new InvalidDataException("unsupported-format");
            }

            protected static string TempPath(string path) => path + ".dmtmp";

            protected static void ReplaceFile(string tmp, string path)
            {
                if (File.Exists(path))
                {
                    try { File.Replace(tmp, path, null); return; }
                    catch (PlatformNotSupportedException) { }
                    catch (IOException) { }
                }
                File.Move(tmp, path, true);
            }
        }

        // ---------------- FLAC ----------------

        sealed class FlacAudio : AudioFile
        {
            sealed class Block { public int Type; public byte[] Data; }

            readonly string _path;
            readonly List<Block> _blocks = new();
            long _audioOffset;

            public FlacAudio(string path)
            {
                _path = path;
                using var fs = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 16);
                var magic = new byte[4];
                if (fs.Read(magic, 0, 4) != 4 || magic[0] != 'f' || magic[1] != 'L' || magic[2] != 'a' || magic[3] != 'C')
                    throw new InvalidDataException("not-flac");

                while (true)
                {
                    var bh = new byte[4];
                    if (fs.Read(bh, 0, 4) != 4) throw new InvalidDataException("truncated-metadata");
                    int type = bh[0] & 0x7F;
                    bool last = (bh[0] & 0x80) != 0;
                    int len = (bh[1] << 16) | (bh[2] << 8) | bh[3];
                    var data = new byte[len];
                    if (len > 0 && fs.Read(data, 0, len) != len) throw new InvalidDataException("truncated-block");
                    _blocks.Add(new Block { Type = type, Data = data });
                    if (last) break;
                    if (_blocks.Count > 4096) throw new InvalidDataException("too-many-blocks");
                }
                _audioOffset = fs.Position;
            }

            public override string Format => "flac";

            public override int SampleRate
            {
                get
                {
                    var si = _blocks.FirstOrDefault(b => b.Type == 0);
                    if (si == null || si.Data.Length < 34) return 0;
                    var p = si.Data;
                    return (p[10] << 12) | (p[11] << 4) | (p[12] >> 4);
                }
            }

            public override double Duration
            {
                get
                {
                    var si = _blocks.FirstOrDefault(b => b.Type == 0);
                    if (si == null || si.Data.Length < 34) return 0;
                    var p = si.Data;
                    long total = ((long)(p[13] & 0x0F) << 32) | ((long)p[14] << 24) | ((long)p[15] << 16) | ((long)p[16] << 8) | p[17];
                    int sr = SampleRate;
                    return sr > 0 ? total / (double)sr : 0;
                }
            }

            List<string> Comments()
            {
                var blk = _blocks.FirstOrDefault(b => b.Type == 4);
                if (blk == null) return new List<string>();
                return ParseVorbis(blk.Data);
            }

            static List<string> ParseVorbis(byte[] d)
            {
                var list = new List<string>();
                try
                {
                    int p = 0;
                    int vlen = BitConverter.ToInt32(d, p); p += 4;
                    p += vlen;                       // vendor 字符串跳过
                    int cnt = BitConverter.ToInt32(d, p); p += 4;
                    for (int i = 0; i < cnt && p + 4 <= d.Length; i++)
                    {
                        int len = BitConverter.ToInt32(d, p); p += 4;
                        if (len < 0 || p + len > d.Length) break;
                        list.Add(Encoding.UTF8.GetString(d, p, len));
                        p += len;
                    }
                }
                catch { }
                return list;
            }

            static byte[] BuildVorbis(List<string> fields)
            {
                using var ms = new MemoryStream();
                var vendor = Encoding.UTF8.GetBytes("DreamMusic TagWriter");
                ms.Write(BitConverter.GetBytes(vendor.Length));
                ms.Write(vendor);
                ms.Write(BitConverter.GetBytes(fields.Count));
                foreach (var f in fields)
                {
                    var b = Encoding.UTF8.GetBytes(f);
                    ms.Write(BitConverter.GetBytes(b.Length));
                    ms.Write(b);
                }
                return ms.ToArray();
            }

            public override string GetField(string key)
            {
                foreach (var c in Comments())
                {
                    int eq = c.IndexOf('=');
                    if (eq <= 0) continue;
                    if (!c.Substring(0, eq).Equals(key, StringComparison.OrdinalIgnoreCase)) continue;
                    return c.Substring(eq + 1);
                }
                return null;
            }

            public override string GetLyric()
            {
                return GetField("LYRICS") ?? GetField("UNSYNCEDLYRICS") ?? GetField("SYNCEDLYRICS");
            }

            /// <summary>写一个字段：同名旧值去掉，新值放最前；写 LYRICS 时顺手清掉行级/同步歌词字段</summary>
            void Mutate(string key, string value)
            {
                bool isLyric = key.Equals("LYRICS", StringComparison.OrdinalIgnoreCase);
                var kept = new List<string>();
                foreach (var c in Comments())
                {
                    int eq = c.IndexOf('=');
                    string k = eq > 0 ? c.Substring(0, eq) : c;
                    bool drop = k.Equals(key, StringComparison.OrdinalIgnoreCase)
                             || (isLyric && (k.Equals("UNSYNCEDLYRICS", StringComparison.OrdinalIgnoreCase)
                                          || k.Equals("SYNCEDLYRICS", StringComparison.OrdinalIgnoreCase)));
                    if (drop) continue;
                    kept.Add(c);
                }
                if (value != null) kept.Insert(0, key + "=" + value);

                var blk = _blocks.FirstOrDefault(b => b.Type == 4);
                var bytes = BuildVorbis(kept);
                if (blk == null) _blocks.Add(new Block { Type = 4, Data = bytes });
                else blk.Data = bytes;
            }

            public override void SetLyric(string text) => Mutate("LYRICS", string.IsNullOrEmpty(text) ? null : text);
            public override void SetField(string key, string value) => Mutate(key, value);

            public override void Save()
            {
                var tmp = TempPath(_path);
                using (var src = new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20))
                using (var dst = new FileStream(tmp, FileMode.Create, FileAccess.Write, FileShare.None, 1 << 20))
                {
                    dst.Write(new byte[] { (byte)'f', (byte)'L', (byte)'a', (byte)'C' });
                    for (int i = 0; i < _blocks.Count; i++)
                    {
                        var b = _blocks[i];
                        bool last = i == _blocks.Count - 1;
                        int len = b.Data.Length;
                        dst.WriteByte((byte)((last ? 0x80 : 0) | (b.Type & 0x7F)));
                        dst.WriteByte((byte)((len >> 16) & 0xFF));
                        dst.WriteByte((byte)((len >> 8) & 0xFF));
                        dst.WriteByte((byte)(len & 0xFF));
                        dst.Write(b.Data, 0, len);
                    }
                    src.Seek(_audioOffset, SeekOrigin.Begin);
                    src.CopyTo(dst, 1 << 20);
                }
                ReplaceFile(tmp, _path);
            }

            public override (long bytes, string sha) AudioHash()
            {
                using var fs = new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20);
                fs.Seek(_audioOffset, SeekOrigin.Begin);
                using var sha = SHA1.Create();
                var buf = new byte[1 << 20];
                long total = 0;
                int n;
                while ((n = fs.Read(buf, 0, buf.Length)) > 0)
                {
                    sha.TransformBlock(buf, 0, n, null, 0);
                    total += n;
                }
                sha.TransformFinalBlock(Array.Empty<byte>(), 0, 0);
                return (total, Convert.ToHexString(sha.Hash));
            }
        }

        // ---------------- MP3 / ID3v2 ----------------

        sealed class Mp3Audio : AudioFile
        {
            sealed class Frame { public string Id; public byte[] Data; public byte Flags1; public byte Flags2; }

            readonly string _path;
            readonly List<Frame> _frames = new();
            byte _major = 4;          // 3 = v2.3, 4 = v2.4
            byte _rev;
            byte _headerFlags;
            long _audioOffset;
            long _tagTotal;
            long _lengthAtLoad;

            public Mp3Audio(string path)
            {
                _path = path;
                _lengthAtLoad = new FileInfo(path).Length;
                using (var fs = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 16))
                {
                    var head = new byte[10];
                    int n = fs.Read(head, 0, 10);
                    bool hasTag = n >= 10 && head[0] == 'I' && head[1] == 'D' && head[2] == '3';
                    if (!hasTag)
                    {
                        _major = 4;
                        _audioOffset = 0;
                        _tagTotal = 0;
                        SampleRateFromStream(fs, 0);
                        return;
                    }

                    _major = head[3];
                    _rev = head[4];
                    _headerFlags = head[5];
                    if (_major < 3) throw new InvalidDataException("id3v2.2-unsupported");
                    if ((_headerFlags & 0x80) != 0) throw new InvalidDataException("id3-unsynchronised");

                    int size = SyncSafe(head, 6);
                    _tagTotal = 10 + size;
                    _audioOffset = _tagTotal;

                    var body = new byte[size];
                    if (size > 0 && fs.Read(body, 0, size) != size) throw new InvalidDataException("id3-truncated");

                    int p = 0;
                    while (p + 10 <= size)
                    {
                        if (body[p] == 0) break;                                   // 进 padding
                        string id = Encoding.ASCII.GetString(body, p, 4);
                        if (id.Any(ch => !(char.IsLetterOrDigit(ch)))) break;
                        int fsize = _major >= 4 ? SyncSafe(body, p + 4) : ((body[p + 4] << 24) | (body[p + 5] << 16) | (body[p + 6] << 8) | body[p + 7]);
                        if (fsize < 0) break;
                        if (_major >= 4) fsize = SyncSafe(body, p + 4);
                        if (fsize == 0) break;
                        if (p + 10 + fsize > size) break;
                        var data = new byte[fsize];
                        Array.Copy(body, p + 10, data, 0, fsize);
                        _frames.Add(new Frame { Id = id, Data = data, Flags1 = body[p + 8], Flags2 = body[p + 9] });
                        p += 10 + fsize;
                    }

                    SampleRateFromStream(fs, _audioOffset);
                }
            }

            int _sampleRate;
            void SampleRateFromStream(FileStream fs, long offset)
            {
                long save = fs.Position;
                fs.Seek(offset, SeekOrigin.Begin);
                var buf = new byte[1 << 16];
                int n = fs.Read(buf, 0, buf.Length);
                fs.Seek(save, SeekOrigin.Begin);
                for (int i = 0; i + 3 < n; i++)
                {
                    if (buf[i] != 0xFF || (buf[i + 1] & 0xE0) != 0xE0) continue;
                    int verBits = (buf[i + 1] >> 3) & 0x03;      // 3=MPEG1, 2=MPEG2, 0=MPEG2.5
                    int layer = (buf[i + 1] >> 1) & 0x03;
                    if (verBits == 1 || layer == 0) continue;
                    int sri = (buf[i + 2] >> 2) & 0x03;
                    if (sri == 3) continue;
                    int[] baseSr = { 44100, 48000, 32000 };
                    int sr = baseSr[sri];
                    if (verBits == 2) sr /= 2;
                    else if (verBits == 0) sr /= 4;
                    _sampleRate = sr;
                    return;
                }
            }

            static int SyncSafe(byte[] b, int o)
            {
                return ((b[o] & 0x7F) << 21) | ((b[o + 1] & 0x7F) << 14) | ((b[o + 2] & 0x7F) << 7) | (b[o + 3] & 0x7F);
            }

            static void WriteSyncSafe(Stream s, int v)
            {
                s.WriteByte((byte)((v >> 21) & 0x7F));
                s.WriteByte((byte)((v >> 14) & 0x7F));
                s.WriteByte((byte)((v >> 7) & 0x7F));
                s.WriteByte((byte)(v & 0x7F));
            }

            public override string Format => "mp3";

            public override int SampleRate => _sampleRate;

            /// <summary>MP3 只按码率估个近似时长，用于报告；写入前后的正确性靠音频字节校验兜底</summary>
            public override double Duration
            {
                get
                {
                    if (_sampleRate <= 0) return 0;
                    using var fs = new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 16);
                    fs.Seek(_audioOffset, SeekOrigin.Begin);
                    var buf = new byte[1 << 16];
                    int n = fs.Read(buf, 0, buf.Length);
                    for (int i = 0; i + 3 < n; i++)
                    {
                        if (buf[i] != 0xFF || (buf[i + 1] & 0xE0) != 0xE0) continue;
                        int verBits = (buf[i + 1] >> 3) & 0x03;
                        int layer = (buf[i + 1] >> 1) & 0x03;
                        int brIdx = (buf[i + 2] >> 4) & 0x0F;
                        if (brIdx == 0 || brIdx == 15) continue;
                        int[] v1l3 = { 0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0 };
                        int[] v2l3 = { 0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0 };
                        int kbps = verBits == 3 ? v1l3[brIdx] : v2l3[brIdx];
                        if (kbps <= 0) continue;
                        // 用载入时的文件长度算，避免写完后再问这个实例时读到新长度
                        long audioBytes = _lengthAtLoad - _audioOffset;
                        return audioBytes * 8.0 / (kbps * 1000.0);
                    }
                    return 0;
                }
            }

            public override string GetField(string key)
            {
                var frameId = key.ToUpperInvariant() switch
                {
                    "TITLE" => "TIT2",
                    "ARTIST" => "TPE1",
                    "ALBUM" => "TALB",
                    _ => key.Length == 4 ? key.ToUpperInvariant() : null
                };
                if (frameId == null) return null;
                var f = _frames.FirstOrDefault(x => x.Id == frameId);
                return f == null ? null : DecodeTextFrame(f.Data).Trim('\0', ' ');
            }

            public override string GetLyric()
            {
                var f = _frames.FirstOrDefault(x => x.Id == "USLT");
                if (f != null) return DecodeUslt(f.Data);
                var t = _frames.FirstOrDefault(x => x.Id == "TXXX");
                if (t != null)
                {
                    var s = DecodeTextFrame(t.Data);
                    if (s.IndexOf("lyric", StringComparison.OrdinalIgnoreCase) >= 0) return s;
                }
                return null;
            }

            static string DecodeUslt(byte[] d)
            {
                if (d.Length < 5) return null;
                byte enc = d[0];
                int p = 4;                                     // 1 编码 + 3 语言
                bool wide = enc == 1 || enc == 2;
                // 跳过 descriptor
                while (p < d.Length - 1)
                {
                    if (wide)
                    {
                        if (d[p] == 0 && d[p + 1] == 0) { p += 2; break; }
                        p += 2;
                    }
                    else
                    {
                        if (d[p] == 0) { p += 1; break; }
                        p += 1;
                    }
                }
                return DecodeString(d, p, d.Length - p, enc);
            }

            static string DecodeTextFrame(byte[] d)
            {
                if (d.Length < 1) return "";
                return DecodeString(d, 1, d.Length - 1, d[0]);
            }

            static string DecodeString(byte[] d, int off, int len, byte enc)
            {
                if (len <= 0) return "";
                switch (enc)
                {
                    case 1:
                        if (len >= 2 && d[off] == 0xFF && d[off + 1] == 0xFE) return Encoding.Unicode.GetString(d, off + 2, len - 2);
                        if (len >= 2 && d[off] == 0xFE && d[off + 1] == 0xFF) return Encoding.BigEndianUnicode.GetString(d, off + 2, len - 2);
                        return Encoding.Unicode.GetString(d, off, len & ~1);
                    case 2:
                        return Encoding.BigEndianUnicode.GetString(d, off, len & ~1);
                    case 3:
                        return new UTF8Encoding(false, false).GetString(d, off, len);
                    default:
                        return Encoding.GetEncoding(28591).GetString(d, off, len);
                }
            }

            static byte[] EncodeUslt(string text, byte major)
            {
                using var ms = new MemoryStream();
                byte enc = major >= 4 ? (byte)3 : (byte)1;
                ms.WriteByte(enc);
                ms.Write(new byte[] { 0x63, 0x68, 0x69 }, 0, 3);   // 语言 "chi"
                if (enc == 1) { ms.WriteByte(0); ms.WriteByte(0); } // descriptor 结束
                else ms.WriteByte(0);
                var body = enc == 1 ? Encoding.Unicode.GetBytes(text) : new UTF8Encoding(false).GetBytes(text);
                if (enc == 1) { ms.WriteByte(0xFF); ms.WriteByte(0xFE); }
                ms.Write(body, 0, body.Length);
                return ms.ToArray();
            }

            public override void SetLyric(string text)
            {
                _frames.RemoveAll(f => f.Id == "USLT");
                if (text != null)
                    _frames.Insert(0, new Frame { Id = "USLT", Data = EncodeUslt(text, _major) });
            }

            public override void SetField(string key, string value) { /* 工具只用到 LYRICS，这里留空 */ }

            public override void Save()
            {
                using var ms = new MemoryStream();
                ms.WriteByte((byte)'I'); ms.WriteByte((byte)'D'); ms.WriteByte((byte)'3');
                ms.WriteByte(_major); ms.WriteByte(_rev); ms.WriteByte(0);
                WriteSyncSafe(ms, 0);
                int bodyStart = (int)ms.Position;

                foreach (var f in _frames)
                {
                    var idb = Encoding.ASCII.GetBytes(f.Id);
                    ms.Write(idb, 0, 4);
                    if (_major >= 4) WriteSyncSafe(ms, f.Data.Length);
                    else
                    {
                        int sz = f.Data.Length;
                        ms.WriteByte((byte)((sz >> 24) & 0xFF));
                        ms.WriteByte((byte)((sz >> 16) & 0xFF));
                        ms.WriteByte((byte)((sz >> 8) & 0xFF));
                        ms.WriteByte((byte)(sz & 0xFF));
                    }
                    ms.WriteByte(f.Flags1);
                    ms.WriteByte(f.Flags2);
                    ms.Write(f.Data, 0, f.Data.Length);
                }

                int bodyLen = (int)ms.Position - bodyStart;
                // 新标签比旧的小就补 padding，保持音频起始偏移不变；大了就整体后移
                long oldBodyCap = _tagTotal > 0 ? _tagTotal - 10 : 0;
                int pad = 0;
                if (oldBodyCap > bodyLen) pad = (int)Math.Min(oldBodyCap - bodyLen, 1 << 20);
                else pad = 1024;
                if (pad > 0) ms.Write(new byte[pad], 0, pad);
                int totalBody = bodyLen + pad;

                ms.Seek(6, SeekOrigin.Begin);
                WriteSyncSafe(ms, totalBody);

                var tag = ms.ToArray();
                var tmp = TempPath(_path);
                using (var src = new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20))
                using (var dst = new FileStream(tmp, FileMode.Create, FileAccess.Write, FileShare.None, 1 << 20))
                {
                    dst.Write(tag, 0, tag.Length);
                    src.Seek(_audioOffset, SeekOrigin.Begin);
                    src.CopyTo(dst, 1 << 20);
                }
                ReplaceFile(tmp, _path);
            }

            public override (long bytes, string sha) AudioHash()
            {
                using var fs = new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20);
                var head = new byte[10];
                int n = fs.Read(head, 0, 10);
                long offset = 0;
                if (n >= 10 && head[0] == 'I' && head[1] == 'D' && head[2] == '3')
                    offset = 10 + SyncSafe(head, 6);
                fs.Seek(offset, SeekOrigin.Begin);
                using var sha = SHA1.Create();
                var buf = new byte[1 << 20];
                long total = 0;
                int read;
                while ((read = fs.Read(buf, 0, buf.Length)) > 0)
                {
                    sha.TransformBlock(buf, 0, read, null, 0);
                    total += read;
                }
                sha.TransformFinalBlock(Array.Empty<byte>(), 0, 0);
                return (total, Convert.ToHexString(sha.Hash));
            }
        }
    }
}