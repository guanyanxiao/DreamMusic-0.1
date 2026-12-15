using NAudio.Wave;

namespace DreamMusic.Desktop;

/// <summary>
/// 多声道源（5.1 / 7.1 等）降混成立体声。
/// waveOut 只认常见的单/双声道，直接拿 6 声道 FLAC 去 Init 会抛
/// "WaveBadFormat calling waveOutOpen"，所以进播放链之前先并到左右两轨。
/// </summary>
internal sealed class DownmixSampleProvider : ISampleProvider
{
    private readonly ISampleProvider _source;
    private readonly int _channels;
    private readonly float[] _frame;

    public DownmixSampleProvider(ISampleProvider source)
    {
        _source = source;
        _channels = Math.Max(1, source.WaveFormat.Channels);
        _frame = new float[_channels];
        WaveFormat = WaveFormat.CreateIeeeFloatWaveFormat(source.WaveFormat.SampleRate, 2);
    }

    public WaveFormat WaveFormat { get; }

    public int Read(float[] buffer, int offset, int count)
    {
        // count 是按输出（双声道）算的，先折算成帧数，再向源要等量的帧
        int frames = count / 2;
        if (frames <= 0) return 0;

        int need = frames * _channels;
        if (_scratch.Length < need) _scratch = new float[need];

        int read = _source.Read(_scratch, 0, need);
        int gotFrames = read / _channels;
        if (gotFrames <= 0) return 0;

        int w = offset;
        for (int f = 0; f < gotFrames; f++)
        {
            int b = f * _channels;
            for (int c = 0; c < _channels; c++) _frame[c] = _scratch[b + c];

            float l, r;
            if (_channels == 1)
            {
                l = r = _frame[0];
            }
            else
            {
                // 通用折叠：0/1 当左右，2 当人声中置，3 在 5.1 里是低频，
                // 其余按左右轮换分摊，系数取 ITU-R BS.775 的常用近似
                l = _frame[0];
                r = _frame[1];
                for (int c = 2; c < _channels; c++)
                {
                    float v = _frame[c];
                    if (_channels >= 6 && c == 3) { l += v * 0.5f; r += v * 0.5f; }
                    else if ((c & 1) == 0) l += v * 0.707f;
                    else r += v * 0.707f;
                }
            }

            buffer[w++] = Clamp(l);
            buffer[w++] = Clamp(r);
        }

        return gotFrames * 2;
    }

    private float[] _scratch = new float[4096];

    private static float Clamp(float v) => v > 1f ? 1f : v < -1f ? -1f : v;
}