using System.IO;
using System.Net.Http;
using DreamMusic.Core;

namespace DreamMusic.Distribution;

/// <summary>
/// 双轨分发方案（仓库：guanyanxiao/DreamMusic）：
/// 1) 轻量安装壳（LightShellAutoFetch）：下载小体积安装壳后自动拉取安装包并部署；
/// 2) 完整一键离线包（FullOfflineBundle）：一次性打包全部内容，方便 GitHub 网页访问不畅或离线环境直接安装。
/// </summary>
public sealed record DistributionPlan(
    DistributionChannelMode Mode,
    string Title,
    string Description,
    string? PackageDownloadUrl,
    string? LocalBundlePath
);

public sealed class InstallShellHelper
{
    public const string DefaultGitHubOwner = "guanyanxiao";
    public const string DefaultRepoName = "DreamMusic";
    public const string DefaultReleasePackageUrl =
        $"https://github.com/{DefaultGitHubOwner}/{DefaultRepoName}/releases/latest/download/梦之音乐_完整离线包.zip";

    private static readonly HttpClient Http = new()
    {
        Timeout = TimeSpan.FromSeconds(25)
    };

    public DistributionPlan CreateLightShellPlan(string remotePackageUrl = DefaultReleasePackageUrl) => new(
        Mode: DistributionChannelMode.LightShellAutoFetch,
        Title: "轻量安装壳（自动拉取安装）",
        Description: "仅需下载轻量安装壳，运行时自动拉取《梦之音乐》安装包并完成部署。",
        PackageDownloadUrl: remotePackageUrl,
        LocalBundlePath: null
    );

    public DistributionPlan CreateFullOfflineBundlePlan(string localBundlePath) => new(
        Mode: DistributionChannelMode.FullOfflineBundle,
        Title: "完整一键包（一次性全部下载安装）",
        Description: "适合 GitHub 网页访问不畅或网络受限场景，一次性获取完整包后直接安装，无需中途拉取。",
        PackageDownloadUrl: null,
        LocalBundlePath: localBundlePath
    );

    /// <summary>
    /// 轻量安装壳自动拉取安装包；若网络/网页访问异常，返回明确提示以便改走完整离线包
    /// </summary>
    public async Task<(bool Ok, string Message, string? DownloadedFilePath)> FetchPackageAsync(
        string packageUrl,
        string targetDownloadDir,
        IProgress<int>? progress = null,
        CancellationToken ct = default)
    {
        if (string.IsNullOrWhiteSpace(packageUrl))
            return (false, "未配置安装包下载地址，建议直接改用完整一键包安装。", null);

        try
        {
            Directory.CreateDirectory(targetDownloadDir);
            string fileName = Path.GetFileName(new Uri(packageUrl).LocalPath);
            if (string.IsNullOrWhiteSpace(fileName))
                fileName = "梦之音乐_完整安装包.zip";

            string destPath = Path.Combine(targetDownloadDir, fileName);

            using var resp = await Http.GetAsync(packageUrl, HttpCompletionOption.ResponseHeadersRead, ct);
            resp.EnsureSuccessStatusCode();

            long? totalBytes = resp.Content.Headers.ContentLength;
            await using var srcStream = await resp.Content.ReadAsStreamAsync(ct);
            await using var dstStream = File.Create(destPath);

            byte[] buffer = new byte[81920];
            long readTotal = 0;
            int read;
            while ((read = await srcStream.ReadAsync(buffer, ct)) > 0)
            {
                await dstStream.WriteAsync(buffer.AsMemory(0, read), ct);
                readTotal += read;
                if (totalBytes.HasValue && totalBytes.Value > 0)
                {
                    int pct = (int)Math.Clamp(readTotal * 100.0 / totalBytes.Value, 0, 100);
                    progress?.Report(pct);
                }
            }

            progress?.Report(100);
            return (true, $"已拉取安装包：{destPath}", destPath);
        }
        catch (Exception ex)
        {
            return (
                false,
                $"自动拉取未成功（{ex.Message}）。若当前访问 GitHub 网页或下载源不流畅，请改用“完整一键包”一次性全部下载安装。",
                null
            );
        }
    }
}
