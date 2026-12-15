using System.IO.Pipes;
using System.Text;

namespace DreamMusic.Shell.Win;

/// <summary>
/// 单实例：把它做成默认播放器以后，用户会在资源管理器里反复双击音频文件。
/// 每双击一次就起一个进程，任务栏会堆一排窗口、还会抢音频设备——所以第二个实例
/// 只负责把路径从管道丢给已经在跑的那个，然后自己安静退出。
/// </summary>
public sealed class SingleInstance : IDisposable
{
    private const string MutexName = @"Local\DreamMusic.Shell.SingleInstance";
    private const string PipeName = "DreamMusic.Shell.Ipc";

    private readonly Mutex _mutex;
    private readonly string _id = Guid.NewGuid().ToString("N");
    private CancellationTokenSource? _cts;

    /// <summary>收到别的实例转发过来的文件路径。</summary>
    public event Action<string[]>? FilesReceived;

    private SingleInstance(Mutex mutex) => _mutex = mutex;

    /// <summary>
    /// 返回 null 表示"已经有一个在跑，而且路径已经递过去了，这个进程该退出"。
    /// </summary>
    public static SingleInstance? TryAcquire(string[] args)
    {
        var mutex = new Mutex(true, MutexName, out bool created);
        if (!created)
        {
            // 已经有主实例：把这次启动带的路径塞过去
            Forward(args);
            mutex.Dispose();
            return null;
        }
        return new SingleInstance(mutex);
    }

    private static void Forward(string[] args)
    {
        var files = args.Where(a => !a.StartsWith('-') && !string.IsNullOrWhiteSpace(a)).ToArray();
        // 没有文件（比如用户又点了一次图标）：也要通知主实例把窗口叫到前面
        var payload = string.Join("\n", files);
        try
        {
            using var client = new NamedPipeClientStream(".", PipeName, PipeDirection.Out);
            client.Connect(600);
            using var w = new StreamWriter(client, new UTF8Encoding(false)) { AutoFlush = true };
            w.Write(payload);
        }
        catch
        {
            // 主实例正好在退出：这时候起新窗口也合理，但这里拿不到 mutex 了，只能作罢
        }
    }

    public void Start()
    {
        _cts = new CancellationTokenSource();
        _ = Task.Run(() => LoopAsync(_cts.Token));
    }

    private async Task LoopAsync(CancellationToken ct)
    {
        while (!ct.IsCancellationRequested)
        {
            try
            {
                using var server = new NamedPipeServerStream(
                    PipeName, PipeDirection.In, 1, PipeTransmissionMode.Byte, PipeOptions.Asynchronous);
                await server.WaitForConnectionAsync(ct).ConfigureAwait(false);

                using var reader = new StreamReader(server, new UTF8Encoding(false));
                var text = await reader.ReadToEndAsync(ct).ConfigureAwait(false);
                var files = text.Split('\n', StringSplitOptions.RemoveEmptyEntries);
                FilesReceived?.Invoke(files);
            }
            catch (OperationCanceledException) { return; }
            catch
            {
                // 管道断了就重开一个，不影响主程序
                await Task.Delay(200, ct).ConfigureAwait(false);
            }
        }
    }

    public void Dispose()
    {
        try { _cts?.Cancel(); } catch { }
        try { _mutex.ReleaseMutex(); } catch { }
        try { _mutex.Dispose(); } catch { }
    }
}