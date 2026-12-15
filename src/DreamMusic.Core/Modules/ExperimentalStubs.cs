using DreamMusic.Core;

namespace DreamMusic.Modules;

public sealed class ExperimentalOnlineLyricSource : ILyricSource
{
    public string SourceName => "实验性：外部歌词接口";
    public bool IsExperimental => true;

    public Task<IReadOnlyList<LyricLine>> LoadLyricsAsync(TrackInfo track, CancellationToken ct = default)
    {
        return Task.FromResult<IReadOnlyList<LyricLine>>(Array.Empty<LyricLine>());
    }
}

public sealed class ExperimentalExternalAudioSource : IAudioSourceProvider
{
    public string ProviderName => "实验性：外部音源加载器";
    public bool IsExperimental => true;

    public Task<TrackInfo?> ResolveAsync(string input, CancellationToken ct = default)
    {
        return Task.FromResult<TrackInfo?>(null);
    }
}
