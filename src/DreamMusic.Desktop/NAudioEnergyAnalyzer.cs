using DreamMusic.Core;
using NAudio.Wave;

namespace DreamMusic.Desktop;

internal static class NAudioEnergyAnalyzer
{
    private const int WindowMilliseconds = 100;

    public static AudioEnergyProfile Analyze(string localFilePath, CancellationToken ct)
    {
        using var reader = new AudioFileReader(localFilePath);
        int channels = Math.Max(1, reader.WaveFormat.Channels);
        int framesPerWindow = Math.Max(1, reader.WaveFormat.SampleRate * WindowMilliseconds / 1000);
        float[] samples = new float[framesPerWindow * channels];
        var levels = new List<float>();
        double sumSquares = 0;
        int framesInWindow = 0;

        while (true)
        {
            ct.ThrowIfCancellationRequested();
            int samplesRead = reader.Read(samples, 0, samples.Length);
            if (samplesRead == 0) break;

            int framesRead = samplesRead / channels;
            for (int frame = 0; frame < framesRead; frame++)
            {
                double mono = 0;
                int sampleIndex = frame * channels;
                for (int channel = 0; channel < channels; channel++)
                    mono += samples[sampleIndex + channel];
                mono /= channels;
                sumSquares += mono * mono;
                framesInWindow++;

                if (framesInWindow == framesPerWindow)
                {
                    levels.Add((float)Math.Sqrt(sumSquares / framesInWindow));
                    sumSquares = 0;
                    framesInWindow = 0;
                }
            }
        }

        if (framesInWindow > 0)
            levels.Add((float)Math.Sqrt(sumSquares / framesInWindow));

        float peak = 0;
        foreach (float level in levels)
            if (level > peak) peak = level;

        if (peak > 0)
        {
            for (int i = 0; i < levels.Count; i++)
                levels[i] /= peak;
        }

        return new AudioEnergyProfile(levels, TimeSpan.FromSeconds(
            (double)framesPerWindow / reader.WaveFormat.SampleRate));
    }
}
