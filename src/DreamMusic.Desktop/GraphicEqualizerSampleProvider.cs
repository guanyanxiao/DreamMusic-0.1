using DreamMusic.Core;
using NAudio.Wave;

namespace DreamMusic.Desktop;

internal sealed class GraphicEqualizerSampleProvider : ISampleProvider
{
    private const double Q = 1.41;
    private readonly ISampleProvider _source;
    private readonly double[][] _state1;
    private readonly double[][] _state2;
    private Filter[] _filters = Array.Empty<Filter>();
    private float _preamp = 1;
    private int _enabled;

    public GraphicEqualizerSampleProvider(ISampleProvider source)
    {
        _source = source;
        int channels = Math.Max(1, source.WaveFormat.Channels);
        _state1 = Enumerable.Range(0, AudioEqualizerPresets.FrequenciesHz.Count)
            .Select(_ => new double[channels])
            .ToArray();
        _state2 = Enumerable.Range(0, AudioEqualizerPresets.FrequenciesHz.Count)
            .Select(_ => new double[channels])
            .ToArray();
    }

    public WaveFormat WaveFormat => _source.WaveFormat;

    public void Configure(bool enabled, IReadOnlyList<double> gainsDb)
    {
        if (gainsDb.Count != AudioEqualizerPresets.FrequenciesHz.Count)
            throw new ArgumentException("The equalizer requires exactly 10 bands.", nameof(gainsDb));

        double sampleRate = WaveFormat.SampleRate;
        var filters = new List<Filter>(gainsDb.Count);
        double maxBoost = 0;

        for (int i = 0; i < gainsDb.Count; i++)
        {
            double gain = Math.Clamp(gainsDb[i], -12, 12);
            if (gain > maxBoost) maxBoost = gain;

            double frequency = AudioEqualizerPresets.FrequenciesHz[i];
            if (Math.Abs(gain) < 0.01 || frequency >= sampleRate / 2)
                continue;

            filters.Add(CreatePeakingFilter(i, frequency, gain, sampleRate));
        }

        Volatile.Write(ref _filters, filters.ToArray());
        Volatile.Write(ref _preamp, (float)Math.Pow(10, -maxBoost / 20));
        Volatile.Write(ref _enabled, enabled ? 1 : 0);
    }

    public int Read(float[] buffer, int offset, int count)
    {
        int read = _source.Read(buffer, offset, count);
        if (read == 0 || Volatile.Read(ref _enabled) == 0)
            return read;

        Filter[] filters = Volatile.Read(ref _filters);
        float preamp = Volatile.Read(ref _preamp);
        int channels = Math.Max(1, WaveFormat.Channels);
        int end = offset + read;

        for (int i = offset; i < end; i++)
        {
            int channel = (i - offset) % channels;
            double sample = buffer[i] * preamp;

            foreach (Filter filter in filters)
            {
                int band = filter.Band;
                double output = filter.B0 * sample + _state1[band][channel];
                _state1[band][channel] =
                    filter.B1 * sample - filter.A1 * output + _state2[band][channel];
                _state2[band][channel] = filter.B2 * sample - filter.A2 * output;
                sample = output;
            }

            buffer[i] = (float)Math.Clamp(sample, -1, 1);
        }

        return read;
    }

    private static Filter CreatePeakingFilter(int band, double frequency, double gainDb, double sampleRate)
    {
        double amplitude = Math.Pow(10, gainDb / 40);
        double omega = 2 * Math.PI * frequency / sampleRate;
        double cosine = Math.Cos(omega);
        double alpha = Math.Sin(omega) / (2 * Q);
        double a0 = 1 + alpha / amplitude;

        return new Filter(
            band,
            (1 + alpha * amplitude) / a0,
            (-2 * cosine) / a0,
            (1 - alpha * amplitude) / a0,
            (-2 * cosine) / a0,
            (1 - alpha / amplitude) / a0);
    }

    private readonly record struct Filter(
        int Band,
        double B0,
        double B1,
        double B2,
        double A1,
        double A2);
}
