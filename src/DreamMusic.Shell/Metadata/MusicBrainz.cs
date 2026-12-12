using System.Net.Http;
using System.Text.Json;

namespace DreamMusic.Shell;

/// <summary>
/// 一条曲目的网络资料（来自 MusicBrainz / Cover Art Archive）。
/// 只读网络、只写自己的缓存文件，绝不碰用户的音频标签。
/// </summary>
internal sealed class MbInfo
{
    public string MatchedTitle { get; set; } = "";
    public string MatchedArtist { get; set; } = "";
    public string Year { get; set; } = "";
    public string ReleaseTitle { get; set; } = "";
    public string ReleaseType { get; set; } = "";
    public string Label { get; set; } = "";
    public string Country { get; set; } = "";
    public string RecordingId { get; set; } = "";
    public string ReleaseGroupId { get; set; } = "";
    public string CoverUrl { get; set; } = "";
    public int Score { get; set; }
}

/// <summary>
/// MusicBrainz 元数据补全。官方两条硬规矩都遵守：
///   1) 带能识别身份的 User-Agent，匿名会被 403；
///   2) 每秒最多一次请求（信号量 + 时间戳串行化）。
///
/// 查询分两步：搜索接口只给曲目和艺人，不展开发行版本；
/// 要拿到专辑/年份/厂牌，得用 recording id 再 lookup 一次。
/// 结果落到 %APPDATA%\DreamMusic\mb-cache.json，同一首歌只问一次。
/// </summary>
internal static class MusicBrainz
{
    private const string UserAgent =
        "DreamMusic/1.0 ( https://github.com/guanyanxiao/DreamMusic )";

    private static readonly HttpClient Http = new() { Timeout = TimeSpan.FromSeconds(15) };
    private static readonly SemaphoreSlim Gate = new(1, 1);
    private static readonly object CacheLock = new();
    private static readonly Dictionary<string, MbInfo> Cache = new(StringComparer.OrdinalIgnoreCase);
    private static DateTime _lastCall = DateTime.MinValue;
    private static bool _loaded;

    static MusicBrainz()
    {
        try { Http.DefaultRequestHeaders.TryAddWithoutValidation("User-Agent", UserAgent); }
        catch { }
    }

    private static string CacheFile => Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
        "DreamMusic", "mb-cache.json");

    /// <summary>查询一首歌；命中返回资料，查不到返回 null（不抛异常）。</summary>
    public static async Task<MbInfo?> LookupAsync(string artist, string title, string album)
    {
        if (string.IsNullOrWhiteSpace(title)) return null;

        // 先拿"干净标题"试（本地标签常带（呼吸与生命）这类补充说明），不行再用原样
        var clean = CleanTitle(title);
        var probes = new List<string> { clean };
        if (!string.Equals(clean, title, StringComparison.Ordinal)) probes.Add(title);

        foreach (var probe in probes)
        {
            var key = Norm(artist) + "|" + Norm(probe);
            lock (CacheLock)
            {
                EnsureLoaded();
                if (Cache.TryGetValue(key, out var cached)) return cached;
            }

            var info = await QueryAsync(artist, probe).ConfigureAwait(false);
            if (info != null)
            {
                Save(key, info);
                return info;
            }
        }
        return null;
    }

    /// <summary>搜索 → 命中后按 id lookup 详情 → 合并成一条完整资料。</summary>
    private static async Task<MbInfo?> QueryAsync(string artist, string title)
    {
        var json = await GetJsonAsync(BuildSearchUrl(artist, title)).ConfigureAwait(false);
        if (json == null) return null;

        var info = ParseSearch(json);
        if (info == null) return null;

        // 搜索接口不展开 releases，必须再 lookup 一次才有专辑、年份、厂牌、封面
        if (info.RecordingId.Length > 0 && string.IsNullOrEmpty(info.ReleaseTitle))
        {
            var detail = await GetJsonAsync(
                "https://musicbrainz.org/ws/2/recording/" + info.RecordingId +
                "?fmt=json&inc=releases+artist-credits+labels").ConfigureAwait(false);
            if (detail != null)
            {
                try
                {
                    using var doc = JsonDocument.Parse(detail);
                    ApplyReleases(doc.RootElement, info);
                }
                catch { }
            }
        }

        return info;
    }

    /// <summary>单次 GET：串行化 + 限速 1.1 秒；失败返回 null，不抛。</summary>
    private static async Task<string?> GetJsonAsync(string url)
    {
        await Gate.WaitAsync().ConfigureAwait(false);
        try
        {
            var since = (DateTime.UtcNow - _lastCall).TotalMilliseconds;
            if (since < 1100) await Task.Delay((int)(1100 - since)).ConfigureAwait(false);
            _lastCall = DateTime.UtcNow;

            using var resp = await Http.GetAsync(url).ConfigureAwait(false);
            if (!resp.IsSuccessStatusCode) return null;
            return await resp.Content.ReadAsStringAsync().ConfigureAwait(false);
        }
        catch
        {
            return null;
        }
        finally
        {
            Gate.Release();
        }
    }

    /// <summary>把「曲名 (中文副标) [Live] - Remastered」削成干净曲名，精确匹配才认。</summary>
    private static string CleanTitle(string title)
    {
        var t = title.Trim();
        t = System.Text.RegularExpressions.Regex.Replace(t, @"[（(\[【].*?[）)\]】]", " ").Trim();
        t = System.Text.RegularExpressions.Regex.Replace(t, @"\s+-\s+.*$", "").Trim();
        return string.IsNullOrWhiteSpace(t) ? title : t;
    }

    private static string BuildSearchUrl(string artist, string title)
    {
        // 只用「曲名 + 艺人」：专辑名本地和 MB 常常对不上，带上反而把结果打空
        var query = $"recording:\"{title}\"";
        if (!string.IsNullOrWhiteSpace(artist)) query += $" AND artist:\"{artist}\"";

        return "https://musicbrainz.org/ws/2/recording?fmt=json&limit=5"
             + "&inc=releases+artist-credits+labels"
             + "&query=" + Uri.EscapeDataString(query);
    }

    private static MbInfo? ParseSearch(string json)
    {
        using var doc = JsonDocument.Parse(json);
        if (!doc.RootElement.TryGetProperty("recordings", out var recs) || recs.ValueKind != JsonValueKind.Array)
            return null;

        // 按 score 取最像的那条；低于 70 一般认为不是同一首
        JsonElement best = default;
        var bestScore = 0;
        foreach (var r in recs.EnumerateArray())
        {
            var score = 0;
            if (r.TryGetProperty("score", out var s) && s.ValueKind == JsonValueKind.Number)
                score = (int)s.GetDouble();
            if (score > bestScore) { bestScore = score; best = r; }
        }
        if (bestScore < 70) return null;

        var info = new MbInfo
        {
            Score = bestScore,
            MatchedTitle = Str(best, "title"),
            RecordingId = Str(best, "id"),
        };
        ApplyCredits(best, info);
        ApplyReleases(best, info);
        return info;
    }

    private static void ApplyCredits(JsonElement rec, MbInfo info)
    {
        if (!rec.TryGetProperty("artist-credit", out var credits) || credits.ValueKind != JsonValueKind.Array)
            return;
        foreach (var c in credits.EnumerateArray())
        {
            var name = Str(c, "name");
            if (!string.IsNullOrWhiteSpace(name)) { info.MatchedArtist = name; return; }
        }
    }

    /// <summary>从 recording 对象里读发行版本（搜索接口一般没有，lookup 详情才有）。</summary>
    private static void ApplyReleases(JsonElement rec, MbInfo info)
    {
        if (rec.TryGetProperty("releases", out var releases)
            && releases.ValueKind == JsonValueKind.Array
            && releases.GetArrayLength() > 0)
        {
            // 在多个版本里挑信息最全的一条：有日期、是正式专辑、有厂牌
            JsonElement pick = default;
            var pickScore = -1;
            foreach (var rel in releases.EnumerateArray())
            {
                var date = Str(rel, "date");
                var rgType = Str(rel, "release-group", "primary-type");
                var hasLabel = rel.TryGetProperty("label-info", out var li0)
                    && li0.ValueKind == JsonValueKind.Array && li0.GetArrayLength() > 0;
                var score = (date.Length >= 4 ? 2 : 0)
                          + (rgType.Equals("Album", StringComparison.OrdinalIgnoreCase) ? 2 : 0)
                          + (hasLabel ? 1 : 0);
                if (score > pickScore) { pickScore = score; pick = rel; }
            }

            if (pick.ValueKind == JsonValueKind.Object)
            {
                var date = Str(pick, "date");
                if (date.Length >= 4) info.Year = date[..4];
                info.ReleaseTitle = Str(pick, "title");
                info.ReleaseType = Str(pick, "release-group", "primary-type");
                info.Country = Str(pick, "country");
                info.ReleaseGroupId = Str(pick, "release-group", "id");

                if (pick.TryGetProperty("label-info", out var li) && li.ValueKind == JsonValueKind.Array)
                {
                    foreach (var l in li.EnumerateArray())
                    {
                        var name = Str(l, "label", "name");
                        if (!string.IsNullOrWhiteSpace(name)) { info.Label = name; break; }
                    }
                }
            }
        }

        // 没有发行版本时，recording 自身也带首发日期，至少能补个年份
        if (info.Year.Length == 0)
        {
            var first = Str(rec, "first-release-date");
            if (first.Length >= 4) info.Year = first[..4];
        }

        if (info.CoverUrl.Length == 0 && info.ReleaseGroupId.Length > 0)
            info.CoverUrl = "https://coverartarchive.org/release-group/" + info.ReleaseGroupId + "/front-250";
    }

    private static string Str(JsonElement e, params string[] path)
    {
        for (var i = 0; i < path.Length; i++)
        {
            if (e.ValueKind != JsonValueKind.Object || !e.TryGetProperty(path[i], out e)) return "";
            if (i == path.Length - 1)
                return e.ValueKind == JsonValueKind.String ? (e.GetString() ?? "") : "";
        }
        return "";
    }

    private static string Norm(string s) => (s ?? "").Trim().ToLowerInvariant();

    // ---------------- 缓存 ----------------

    private static void EnsureLoaded()
    {
        if (_loaded) return;
        _loaded = true;
        try
        {
            if (!File.Exists(CacheFile)) return;
            var json = File.ReadAllText(CacheFile);
            var map = JsonSerializer.Deserialize<Dictionary<string, MbInfo>>(json);
            if (map == null) return;
            foreach (var kv in map) Cache[kv.Key] = kv.Value;
        }
        catch { }
    }

    private static void Save(string key, MbInfo info)
    {
        lock (CacheLock)
        {
            Cache[key] = info;
            try
            {
                Directory.CreateDirectory(Path.GetDirectoryName(CacheFile)!);
                var map = new Dictionary<string, MbInfo>(Cache, StringComparer.OrdinalIgnoreCase);
                File.WriteAllText(CacheFile,
                    JsonSerializer.Serialize(map, new JsonSerializerOptions { WriteIndented = false }));
            }
            catch { }
        }
    }
}