using NAudio.Wave;

namespace DreamMusic.Desktop;

/// <summary>
/// 时间拉伸（变速不变调）：WSOLA，固定输出帧长 + 输入按 Stretch 步进，
/// 每帧起点在目标位置附近做一小段互相关搜索，挑一个和上一帧尾巴接得最顺的位置，
/// 再汉宁窗重叠相加。Stretch &gt; 1 变慢（拉长），&lt; 1 变快。
///
/// 为什么不用现成的 SMB 移相器：那玩意儿在 48k/192k 实时链里跟不上，
/// 实测 1.5 倍速只跑出 1.2 倍，慢放还会断续。自己写一份虽然朴素，但时长是准的。
/// </summary>
public sealed class TimeStretchSampleProvider : ISampleProvider
{
    private const int FrameSize = 1024;          // 48k 下约 21ms
    private const int HopOut = FrameSize / 2;    // 50% 重叠
    private const int SearchTol = 192;           // 互相关搜索半径（帧）
    private const int BufFrames = 8192;

    private readonly ISampleProvider _src;
    private readonly int _ch;
    private readonly float[] _win;
    private readonly float[] _pending;           // 上一帧的后半，等下一帧来加
    private readonly float[] _buf;
    private readonly Queue<float> _out = new();

    private int _bufFrames;
    private double _pos;
    private float[] _ref = [];
    private bool _eof;
    private bool _drained;
    private double _stretch = 1.0;

    public TimeStretchSampleProvider(ISampleProvider source)
    {
        _src = source;
        _ch = source.WaveFormat.Channels;
        _buf = new float[BufFrames * _ch];
        _pending = new float[HopOut * _ch];
        _win = new float[FrameSize];
        for (int i = 0; i < FrameSize; i++)
            _win[i] = (float)(0.5 - 0.5 * Math.Cos(2 * Math.PI * i / FrameSize));
    }

    public WaveFormat WaveFormat => _src.WaveFormat;

    /// <summary>时间倍率：2 = 慢一倍，0.5 = 快一倍。</summary>
    public double Stretch
    {
        get => _stretch;
        set => _stretch = Math.Clamp(value, 0.25, 4.0);
    }

    public int Read(float[] buffer, int offset, int count)
    {
        int produced = 0;
        while (produced < count)
        {
            if (_out.Count == 0 && !ProduceFrame()) break;
            int take = Math.Min(count - produced, _out.Count);
            for (int i = 0; i < take; i++) buffer[offset + produced + i] = _out.Dequeue();
            produced += take;
        }
        return produced;
    }

    private bool ProduceFrame()
    {
        if (_drained) return false;

        EnsureData();
        if (_bufFrames < FrameSize)
        {
            _drained = true;
            return false;
        }

        int ch = _ch;
        int baseStart = (int)_pos;
        int maxStart = _bufFrames - FrameSize;
        if (maxStart < 0) { _drained = true; return false; }

        int lo = Math.Max(0, baseStart - SearchTol);
        int hi = Math.Min(maxStart, baseStart + SearchTol);
        if (lo > maxStart) lo = maxStart;
        if (hi < lo) hi = lo;
        if (lo > hi) lo = hi;

        int best = Math.Clamp(baseStart, lo, hi);
        if (_ref.Length > 0 && hi > lo)
        {
            double bestScore = double.NegativeInfinity;
            for (int s = lo; s <= hi; s += 3)
            {
                double score = Correlate(s);
                if (score > bestScore) { bestScore = score; best = s; }
            }
        }

        for (int i = 0; i < FrameSize; i++)
        {
            float w = _win[i];
            int src = (best + i) * ch;
            if (i < HopOut)
            {
                int d = i * ch;
                for (int c = 0; c < ch; c++)
                    _out.Enqueue(_pending[d + c] + _buf[src + c] * w);
            }
            else
            {
                int d = (i - HopOut) * ch;
                for (int c = 0; c < ch; c++)
                    _pending[d + c] = _buf[src + c] * w;
            }
        }

        _ref = new float[HopOut * ch];
        Array.Copy(_buf, (best + HopOut) * ch, _ref, 0, HopOut * ch);

        // 输出走固定 hop，输入按 1/Stretch 步进：Stretch 就是"输出时长 ÷ 输入时长"
        _pos += HopOut / _stretch;
        return true;
    }

    /// <summary>候选帧前段与上一帧尾巴的归一化互相关，越大代表接得越顺。</summary>
    private double Correlate(int start)
    {
        int ch = _ch;
        double sum = 0;
        double norm = 0;
        for (int i = 0; i < HopOut; i += 2)
        {
            float a = _ref[i * ch];
            float b = _buf[(start + i) * ch];
            sum += a * b;
            norm += b * b;
        }
        return norm > 1e-6 ? sum / Math.Sqrt(norm) : 0;
    }

    private void EnsureData()
{
    for (int guard = 0; guard < 64; guard++)
    {
        int want = (int)_pos + SearchTol + FrameSize + 2;
        if (want > BufFrames)
        {
            Compact();
            want = (int)_pos + SearchTol + FrameSize + 2;
            if (want > BufFrames) return;
        }

        if (_bufFrames >= want) return;
        if (_eof) return;

        int space = BufFrames - _bufFrames;
        if (space <= 0) { Compact(); continue; }

        int read = _src.Read(_buf, _bufFrames * _ch, space * _ch);
        if (read <= 0) { _eof = true; return; }
        _bufFrames += read / _ch;
    }
}

/// <summary>把已经走过去的数据扔掉，给后面腾地方。</summary>
private void Compact()
{
    int ch = _ch;
    int cut = (int)_pos - SearchTol;
    if (cut <= 0) return;
    if (cut >= _bufFrames) { _bufFrames = 0; _pos -= cut; return; }
    int keep = _bufFrames - cut;
    if (keep > 0) Array.Copy(_buf, cut * ch, _buf, 0, keep * ch);
    _bufFrames = keep;
    _pos -= cut;
}
}