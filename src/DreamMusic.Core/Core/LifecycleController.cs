namespace DreamMusic.Core;

/// <summary>
/// 统一调度：只唤醒正在使用的组件，关闭/不用时立刻休眠或释放
/// </summary>
public sealed class LifecycleController
{
    private readonly Dictionary<string, ILifecycleAware> _modules = new();

    public void Register(ILifecycleAware module)
    {
        _modules[module.ModuleId] = module;
    }

    public void WakeUp(string moduleId)
    {
        if (_modules.TryGetValue(moduleId, out var mod) && !mod.IsActive)
        {
            mod.OnActivate();
        }
    }

    public void Sleep(string moduleId)
    {
        if (_modules.TryGetValue(moduleId, out var mod) && mod.IsActive)
        {
            mod.OnDeactivate();
        }
    }

    public void DisposeAll()
    {
        foreach (var mod in _modules.Values)
        {
            if (mod.IsActive) mod.OnDeactivate();
            mod.OnDispose();
        }
        _modules.Clear();
    }
}
