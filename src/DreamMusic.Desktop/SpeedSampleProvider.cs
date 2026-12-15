using NAudio.Wave;

namespace DreamMusic.Desktop;

/// <summary>
/// 变速读取：按浮点步进扫源采样，rate &gt; 1 变快、&lt; 1 变慢。
/// 纯线性插值重采样，音高会跟着变；要"变速不变调"就在后面串一级
/// <see cref="NAudio.Wave.SampleProviders.SmbPitchShiftingSampleProvider"/> 反向补偿。
/// 内部自己维护一块预读缓冲，避免每帧都往 source.Read 里钻。
/// </summary>
public sealed class SpeedSampleProvider : ISampleProvider
{
    private const int BufferFrames = 16384;

    private readonly ISampleProvider _source;
    private readonly int _channels;
    private readonly float[] _buffer;
    private int _frames;   // 缓冲里当前有效帧数
    private double _pos;   // 读取位置（单位：帧，带小数）
    private float _rate = 1f;

    public SpeedSampleProvider(ISampleProvider source)
    {
        _source = source;
        _channels = source.WaveFormat.Channels;
        _buffer = new float[BufferFrames * _channels];
    }

    public WaveFormat WaveFormat => _source.WaveFormat;

    /// <summary>0.25 ~ 4.0。1 为原速。</summary>
    public float Rate
    {
        get => _rate;
        set => _rate = Math.Clamp(value, 0.25f, 4f);
    }

    public int Read(float[] buffer, int offset, int count)
    {
        int ch = _channels;
        int want = count / ch;
        int done = 0;

        while (done < want)
        {
            int i = (int)_pos;
            if (i + 1 >= _frames)
            {
                if (!Fill()) break;   // 源到头了
                continue;
            }

            float frac = (float)(_pos - i);
            int s = i * ch;
            int d = offset + done * ch;
            for (int c = 0; c < ch; c++)
            {
                float a = _buffer[s + c];
                buffer[d + c] = a + (_buffer[s + ch + c] - a) * frac;
            }
            _pos += _rate;
            done++;
        }

        // 短读交给上层当"放完了"，别补静音，否则 Ended 永远不触发
        return done * ch;
    }

    /// <summary>把已消费的帧扔掉，再向源要一批新的。</summary>
    private bool Fill()
    {
        int ch = _channels;
        int consumed = (int)_pos;
        int keep = Math.Max(0, _frames - consumed);

        if (consumed > 0)
        {
            if (keep > 0) Array.Copy(_buffer, consumed * ch, _buffer, 0, keep * ch);
            _pos -= consumed;
            _frames = keep;
        }

        int space = BufferFrames - _frames;
        if (space <= 0) return true;

        int read = _source.Read(_buffer, _frames * ch, space * ch);
        if (read <= 0) return false;

        _frames += read / ch;
        return true;
    }
}