namespace DreamMusic.Core;

public sealed record AudioEqualizerPresetDefinition(
    string Id,
    string Name,
    IReadOnlyList<double> GainsDb
);

public static class AudioEqualizerPresets
{
    public static IReadOnlyList<double> FrequenciesHz { get; } =
        Array.AsReadOnly(new double[] { 31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000 });

    public static IReadOnlyList<AudioEqualizerPresetDefinition> All { get; } =
        Array.AsReadOnly(new[]
        {
            new AudioEqualizerPresetDefinition("Flat", "平直", Gains(0, 0, 0, 0, 0, 0, 0, 0, 0, 0)),
            new AudioEqualizerPresetDefinition("Bass", "低音增强", Gains(4, 3, 2, 1, 0, 0, 0, 0, 0, 0)),
            new AudioEqualizerPresetDefinition("Vocal", "人声清晰", Gains(-2, -1, 0, 2, 3, 4, 3, 1, 0, -1)),
            new AudioEqualizerPresetDefinition("Pop", "流行", Gains(-1, 1, 2, 2, 0, -1, 1, 2, 2, 1)),
            new AudioEqualizerPresetDefinition("Rock", "摇滚", Gains(3, 2, 0, -1, -1, 1, 2, 3, 3, 2)),
            new AudioEqualizerPresetDefinition("Classical", "古典", Gains(3, 2, 1, 0, -1, -1, 0, 2, 3, 4)),
            new AudioEqualizerPresetDefinition("Jazz", "爵士", Gains(2, 1, 0, 2, -1, -1, 0, 1, 2, 3)),
            new AudioEqualizerPresetDefinition("Custom", "自定义", Gains(0, 0, 0, 0, 0, 0, 0, 0, 0, 0))
        });

    public static bool TryGet(string id, out AudioEqualizerPresetDefinition preset)
    {
        preset = All.FirstOrDefault(x => x.Id == id)!;
        return preset != null;
    }

    public static double[] NormalizeGains(IReadOnlyList<double>? gains)
    {
        var result = new double[FrequenciesHz.Count];
        if (gains == null) return result;

        for (int i = 0; i < Math.Min(gains.Count, result.Length); i++)
            result[i] = Math.Clamp(gains[i], -12, 12);
        return result;
    }

    private static IReadOnlyList<double> Gains(params double[] values) =>
        Array.AsReadOnly(values);
}
