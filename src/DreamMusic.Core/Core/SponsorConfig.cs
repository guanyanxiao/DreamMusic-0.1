using System.IO;

namespace DreamMusic.Core;

/// <summary>
/// 开源赞赏 / 收款码预留配置。
/// 想换成自己的收款码：把图片命名为 sponsor_qr.png 放进应用数据目录（AppSettings.DataDirectory）即可。
/// </summary>
public sealed class SponsorConfig
{
    public string SponsorTitle { get; set; } = "支持《梦之音乐》开发";
    public string? CustomQrImagePath { get; set; }

    /// <summary>返回自定义收款码图片路径；没有则返回 null（界面层改用内置占位图）</summary>
    public string? ResolveQrImagePath()
    {
        if (!string.IsNullOrWhiteSpace(CustomQrImagePath) && File.Exists(CustomQrImagePath))
            return CustomQrImagePath;

        string p = Path.Combine(AppSettings.DataDirectory, "sponsor_qr.png");
        return File.Exists(p) ? p : null;
    }
}
