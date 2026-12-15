using System.IO;
using DreamMusic.Core;

namespace DreamMusic.Modules;

public sealed class LocalAudioSource : IAudioSourceProvider
{
    public string ProviderName => "纯本地文件源";
    public bool IsExperimental => false;

    public Task<TrackInfo?> ResolveAsync(string input, CancellationToken ct = default)
    {
        if (string.IsNullOrWhiteSpace(input) || !File.Exists(input))
            return Task.FromResult<TrackInfo?>(null);

        // 读标签有磁盘 IO，放到线程池，避免卡界面
        return Task.Run<TrackInfo?>(() => TagReader.Read(input), ct);
    }
}
