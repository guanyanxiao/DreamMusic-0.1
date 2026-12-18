using DreamMusic.Core;
using NAudio.Wave;

namespace DreamMusic.Desktop;

internal sealed class WasapiLoopbackSpectrumSource : ISystemAudioSpectrumSource
{
    private const int FftSize = 1024;
    private const int BandCount = IAudioSpectrumSource.MaxBandCount;

    private readonly object _gate = new();
    private readonly object _lifecycleGate = new();
    private readonly AudioSpectrumAnalyzer _analyzer = new(FftSize);
    private readonly float[] _sampleWindow = new float[FftSize];
    private readonly float[] _bands = new float[BandCount];
    private WasapiLoopbackCapture? _capture;
    private int _writePosition;
    private int _samplesWritten;
    private volatile bool _enabled;
    private bool _disposed;

    public event Action<Exception>? CaptureFailed;

    public void SetSpectrumEnabled(bool enabled)
    {
        lock (_lifecycleGate)
            SetSpectrumEnabledCore(enabled);
    }

    private void SetSpectrumEnabledCore(bool enabled)
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        if (_enabled == enabled)
            return;

        if (enabled)
        {
            lock (_gate)
            {
                Array.Clear(_sampleWindow);
                Array.Clear(_bands);
                _writePosition = 0;
                _samplesWritten = 0;
            }
            var capture = new WasapiLoopbackCapture();
            capture.DataAvailable += OnDataAvailable;
            capture.RecordingStopped += OnRecordingStopped;
            _capture = capture;
            _enabled = true;
            try
            {
                capture.StartRecording();
            }
            catch
            {
                _enabled = false;
                _capture = null;
                capture.DataAvailable -= OnDataAvailable;
                capture.RecordingStopped -= OnRecordingStopped;
                capture.Dispose();
                throw;
            }
            return;
        }

        _enabled = false;
        var oldCapture = _capture;
        _capture = null;
        if (oldCapture == null)
            return;
        oldCapture.DataAvailable -= OnDataAvailable;
        oldCapture.RecordingStopped -= OnRecordingStopped;
        oldCapture.StopRecording();
        oldCapture.Dispose();
    }

    public bool TryGetSpectrum(Span<float> bands)
    {
        if (bands.Length < IAudioSpectrumSource.BandCount ||
            bands.Length > BandCount)
            return false;

        lock (_gate)
        {
            if (!_enabled)
                return false;
            _bands.AsSpan(0, bands.Length).CopyTo(bands);
        }
        return true;
    }

    private void OnDataAvailable(object? sender, WaveInEventArgs e)
    {
        var capture = _capture;
        if (!_enabled || capture == null)
            return;

        WaveFormat format = capture.WaveFormat.AsStandardWaveFormat();
        int bytesPerSample = format.BitsPerSample / 8;
        int blockAlign = format.BlockAlign;
        if (bytesPerSample is < 1 or > 4 || blockAlign < bytesPerSample * format.Channels)
        {
            CaptureFailed?.Invoke(new NotSupportedException(
                $"Unsupported WASAPI loopback format: {format}."));
            ThreadPool.QueueUserWorkItem(_ =>
            {
                try
                {
                    SetSpectrumEnabled(false);
                }
                catch (Exception exception)
                {
                    CaptureFailed?.Invoke(exception);
                }
            });
            return;
        }

        lock (_gate)
        {
            int frames = e.BytesRecorded / blockAlign;
            for (int frame = 0; frame < frames; frame++)
            {
                double mixed = 0;
                int frameOffset = frame * blockAlign;
                for (int channel = 0; channel < format.Channels; channel++)
                {
                    int offset = frameOffset + channel * bytesPerSample;
                    mixed += DecodeSample(
                        e.Buffer.AsSpan(offset, bytesPerSample),
                        format.BitsPerSample,
                        format.Encoding == WaveFormatEncoding.IeeeFloat);
                }

                _sampleWindow[_writePosition] =
                    (float)Math.Clamp(mixed / format.Channels, -1, 1);
                _writePosition = (_writePosition + 1) % FftSize;
                _samplesWritten = Math.Min(_samplesWritten + 1, FftSize);
            }

            if (_samplesWritten == FftSize)
            {
                Span<float> ordered = stackalloc float[FftSize];
                _sampleWindow.AsSpan(_writePosition).CopyTo(ordered);
                _sampleWindow.AsSpan(0, _writePosition).CopyTo(ordered[(FftSize - _writePosition)..]);
                _analyzer.CalculateBands(ordered, _bands, format.SampleRate);
            }
        }
    }

    private static float DecodeSample(ReadOnlySpan<byte> sample, int bitsPerSample, bool isFloat)
    {
        if (isFloat && bitsPerSample == 32)
            return BitConverter.ToSingle(sample);

        return bitsPerSample switch
        {
            8 => (sample[0] - 128) / 128f,
            16 => BitConverter.ToInt16(sample) / 32768f,
            24 => Decode24Bit(sample) / 8388608f,
            32 => BitConverter.ToInt32(sample) / 2147483648f,
            _ => 0
        };
    }

    private static int Decode24Bit(ReadOnlySpan<byte> sample)
    {
        int value = sample[0] | (sample[1] << 8) | (sample[2] << 16);
        return (value & 0x800000) == 0 ? value : value | unchecked((int)0xFF000000);
    }

    private void OnRecordingStopped(object? sender, StoppedEventArgs e)
    {
        if (e.Exception != null && _enabled)
            CaptureFailed?.Invoke(e.Exception);
    }

    public void Dispose()
    {
        lock (_lifecycleGate)
        {
            if (_disposed)
                return;
            if (_enabled)
                SetSpectrumEnabledCore(false);
            _disposed = true;
            _capture?.Dispose();
            _capture = null;
        }
    }
}
