using System.IO;

namespace DreamMusic.Core;

/// <summary>
/// 用 TagLibSharp 读取真实的标题 / 歌手 / 专辑 / 时长 / 内嵌封面 / 内嵌歌词（USLT 等）。
/// 注意：不能 using TagLib（会和 System.IO.File 重名），所以下面写全名。
/// </summary>
public static class TagReader
{
    /// <summary>一次解析出来的全部信息：标签 + 音频属性。打开一次文件就全拿到，不用解析两遍。</summary>
    public sealed record TrackDetail(
        TrackInfo Info,
        string MimeType,
        int SampleRate,
        int BitsPerSample,
        int BitrateKbps
    );

    public static TrackInfo Read(string path) => ReadDetailed(path).Info;

    public static TrackDetail ReadDetailed(string path)
    {
        string fallbackTitle = Path.GetFileNameWithoutExtension(path);

        try
        {
            using var f = TagLib.File.Create(path);
            var tag = f.Tag;

            string title = string.IsNullOrWhiteSpace(tag.Title) ? fallbackTitle : tag.Title;

            string artist = !string.IsNullOrWhiteSpace(tag.FirstPerformer) ? tag.FirstPerformer
                : !string.IsNullOrWhiteSpace(tag.FirstAlbumArtist) ? tag.FirstAlbumArtist
                : "未知歌手";

            string album = string.IsNullOrWhiteSpace(tag.Album) ? "未知专辑" : tag.Album;

            byte[]? cover = null;
            if (tag.Pictures is { Length: > 0 })
                cover = tag.Pictures[0].Data.Data;

            string? lyrics = string.IsNullOrWhiteSpace(tag.Lyrics) ? null : tag.Lyrics;

            var props = f.Properties;
            var info = new TrackInfo(title, artist, album, path, props.Duration, cover, lyrics);

            return new TrackDetail(
                info,
                f.MimeType ?? "",
                props.AudioSampleRate,
                props.BitsPerSample,
                props.AudioBitrate);
        }
        catch
        {
            var info = new TrackInfo(fallbackTitle, "未知歌手", "未知专辑", path, TimeSpan.Zero);
            return new TrackDetail(info, "", 0, 0, 0);
        }
    }
}