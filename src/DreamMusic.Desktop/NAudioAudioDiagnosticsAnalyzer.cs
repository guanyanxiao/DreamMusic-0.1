using DreamMusic.Core;
using NAudio.Wave;

namespace DreamMusic.Desktop;

internal static class NAudioAudioDiagnosticsAnalyzer
{
    private const float ClippingThreshold = 0.999f;

    public static AudioDiagnosticReport Analyze(string localFilePath, CancellationToken ct)
    {
        var fileInfo = new FileInfo(localFilePath);
        using var reader = new AudioFileReader(localFilePath);
        var buffer = new float[8192];
        long samplesScanned = 0;
        long clippedSamples = 0;
        double peak = 0;
        double sumSquares = 0;
        int read;

        while ((read = reader.Read(buffer, 0, buffer.Length)) > 0)
        {
            ct.ThrowIfCancellationRequested();
            for (int i = 0; i < read; i++)
            {
                double magnitude = Math.Abs(buffer[i]);
                peak = Math.Max(peak, magnitude);
                sumSquares += magnitude * magnitude;
                if (magnitude >= ClippingThreshold)
                    clippedSamples++;
            }

            samplesScanned += read;
        }

        TimeSpan duration = reader.TotalTime;
        double estimatedBitrateKbps = duration.TotalSeconds > 0
            ? fileInfo.Length * 8d / duration.TotalSeconds / 1000d
            : 0;
        double rms = samplesScanned > 0 ? Math.Sqrt(sumSquares / samplesScanned) : 0;

        return new AudioDiagnosticReport(
            Path.GetExtension(localFilePath).TrimStart('.').ToUpperInvariant(),
            reader.WaveFormat.SampleRate,
            reader.WaveFormat.Channels,
            estimatedBitrateKbps,
            ToDbfs(peak),
            ToDbfs(rms),
            clippedSamples,
            samplesScanned,
            duration);
    }

    private static double ToDbfs(double magnitude) =>
        magnitude > 0 ? 20 * Math.Log10(magnitude) : -120;
}
