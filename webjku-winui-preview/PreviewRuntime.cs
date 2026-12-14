using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Net.NetworkInformation;
using System.Globalization;
using WebJku;

namespace WebJku.WinUI;

// The preview is not an installer. Observation and mutation have disjoint
// configurations. Never point a preview mutation at the production port.
internal sealed class PreviewRuntime : IDisposable
{
    internal JsonStore Config { get; }
    internal ServerController Server { get; }
    internal bool Observe { get; }
    internal bool Fixture { get; }
    internal string CapturePath { get; }
    internal bool Verify { get; }
    internal bool VerifyObserver { get; }
    internal string DataDirectory { get; }
    internal int ProductionPort { get; }
    internal bool ProductionAutostart { get; }
    internal PathAccessRule[] ObservedRules { get; }
    internal string ObservedProfile { get; }
    internal PreviewRuntime(string[] args)
    {
        Verify = args.Contains("--verify");
        VerifyObserver = args.Contains("--verify-observer");
        Fixture = args.Contains("--fixture");
        Observe = !Verify && !Fixture && !args.Contains("--sandbox");
        int capture = Array.IndexOf(args,"--capture");
        CapturePath = capture >= 0 && capture+1 < args.Length ? Path.GetFullPath(args[capture+1]) : null;
        var liveRoot = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"webjk");
        var live = new Dictionary<string,object>();
        var path = Path.Combine(liveRoot,"webjk.config.json");
        // Read only, without JsonStore normalization or writing live config.
        if (File.Exists(path))
            live = Json.Map(Json.CreateSerializer().DeserializeObject(AtomicFile.DecodeText(AtomicFile.ReadBounded(path,16*1024*1024))));
        var port = Json.Number(Json.Map(live.GetValueOrDefault("server")),"port");
        ProductionPort = port >= 1024 && port <= 65535 ? (int)port : 32147;
        ObservedProfile = Json.Text(live,"work_profile","balanced");
        ProductionAutostart = Json.Flag(live,"autostart");
        ObservedRules = Json.Array(live,"path_rules").Select(Json.Map).Select(r => new PathAccessRule {
            Path=Json.Text(r,"path"),Read=Json.Flag(r,"read"),Write=Json.Flag(r,"write")
        }).Where(r=>r.Path.Length>0).ToArray();
        DataDirectory = Path.Combine(PreviewLog.Root, Verify || Fixture ? "test-"+Guid.NewGuid().ToString("N") : Observe ? "observer" : "sandbox");
        bool existed = File.Exists(Path.Combine(DataDirectory,"webjk.config.json"));
        Config = new JsonStore(DataDirectory);
        if (Observe) {
            if (Config.Port != ProductionPort) Config.SetPort(ProductionPort);
        } else if (!existed || Config.Port == ProductionPort || Config.Port == 32147) {
            if (existed && File.Exists(Path.Combine(DataDirectory,"wejksv.pid")))
                throw new InvalidOperationException("시험 서버의 기존 PID 기록이 있습니다. 현재 설정을 변경하지 않았습니다.");
            Config.SetPort(FreePort());
        }
        Server = new ServerController(Config);
    }
    private static int FreePort() {
        var listener = new TcpListener(IPAddress.Loopback,0);
        listener.Start();
        try { return ((IPEndPoint)listener.LocalEndpoint).Port; }
        finally { listener.Stop(); }
    }
    internal void RequireSandbox()
    {
        if (Observe || Fixture || Config.Port == ProductionPort || Config.Port == 32147)
            throw new InvalidOperationException("운영 서버에는 미리보기에서 변경을 적용하지 않습니다.");
        // Re-read current production port in case it changed during preview.
        var livePath = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"webjk","webjk.config.json");
        if (File.Exists(livePath))
        {
            var live = Json.Map(Json.CreateSerializer().DeserializeObject(AtomicFile.DecodeText(AtomicFile.ReadBounded(livePath,16*1024*1024))));
            if (Json.Number(Json.Map(live.GetValueOrDefault("server")),"port") == Config.Port)
                throw new InvalidOperationException("운영 서버와 시험 포트가 겹칩니다.");
        }
        var exe = Path.GetFullPath(Server.FindServerExecutable());
        if (!string.Equals(exe,Path.GetFullPath(Path.Combine(AppContext.BaseDirectory,"wejksv.exe")),StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("시험판에 포함된 별도 서버만 제어할 수 있습니다.");
    }
    internal void Start()
    {
        RequireSandbox();
        if (IPGlobalProperties.GetIPGlobalProperties().GetActiveTcpListeners().Any(e=>e.Port==Config.Port))
            throw new IOException("시험 서버 포트가 사용 중입니다.");
        Server.Start();
    }
    internal void Stop() { RequireSandbox(); Server.Stop(); }
    internal void RequireOwnedServer()
    {
        RequireSandbox();
        var pidFile=Path.Combine(DataDirectory,"wejksv.pid");
        var map=Json.Map(Json.CreateSerializer().DeserializeObject(AtomicFile.DecodeText(AtomicFile.ReadBounded(pidFile,65536))));
        var pid=Json.Number(map,"pid");
        using var process=System.Diagnostics.Process.GetProcessById(checked((int)pid));
        if(process.HasExited || !string.Equals(Path.GetFullPath(process.MainModule.FileName),
            Path.GetFullPath(Path.Combine(AppContext.BaseDirectory,"wejksv.exe")),StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("시험 서버의 프로세스를 확인하지 못했습니다.");
    }
    internal void DisposeTestData()
    {
        // No broad recursive deletion; preserve test evidence for audit.
        Dispose();
    }
    public void Dispose() => Server.Dispose();
}
