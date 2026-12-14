using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Dispatching;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage;
using Windows.Storage.Pickers;
using Windows.Graphics.Imaging;
using Microsoft.UI.Xaml.Media.Imaging;
using System.IO;
using System.Globalization;
using WebJku;

namespace WebJku.WinUI;

public sealed partial class MainWindow : Window
{
    private readonly PreviewRuntime _runtime;
    private readonly RecordTable[] _tables = new RecordTable[4];
    private readonly Grid[] _pages = new Grid[5];
    private readonly Button[] _nav = new Button[5];
    private readonly Border[] _indicators = new Border[5];
    private readonly DispatcherQueueTimer _timer;
    private Dictionary<string,object> _state;
    private object[] _renderedDiagnostics;
    private int _page;
    private bool _loading = true, _busy, _refreshing, _closed, _revealed;
    private string _authorityMode;
    private static readonly string[] Titles = {"채팅 세션","접속 기록","오류 진단","접근 제한","권위 문서"};
    private static readonly string[] Descriptions = {
        "채팅 연결 상태와 도구 호출 활동을 확인합니다.",
        "클라이언트별 접속 활동을 확인합니다.",
        "오류와 경고를 점검하고 기록을 관리합니다.",
        "경로별 읽기 및 쓰기 권한을 설정합니다.",
        "MCP 클라이언트에 전달되는 기본 지침입니다."
    };

    public MainWindow(string[] args)
    {
        _runtime = new PreviewRuntime(args);
        InitializeComponent();
        Title = "웹쫀쿠 · WinUI 3 미리보기";
        VersionTitle.Text="웹쫀쿠  v"+typeof(MainWindow).Assembly.GetName().Version.ToString(3);
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(TitleArea);
        AppWindow.ResizeClient(new Windows.Graphics.SizeInt32(1120,800));
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory,"Assets","webjk.ico"));
        AppWindow.TitleBar.ButtonBackgroundColor = Colors.Transparent;
        AppWindow.TitleBar.ButtonInactiveBackgroundColor = Colors.Transparent;
        AppWindow.TitleBar.ButtonForegroundColor = Colors.White;
        AppWindow.TitleBar.ButtonInactiveForegroundColor = Windows.UI.Color.FromArgb(255,182,193,204);
        AppWindow.TitleBar.ButtonHoverBackgroundColor = Windows.UI.Color.FromArgb(255,55,65,75);
        AppWindow.TitleBar.ButtonPressedBackgroundColor = Windows.UI.Color.FromArgb(255,41,47,55);
        if (AppWindow.Presenter is OverlappedPresenter presenter) {
            presenter.PreferredMinimumWidth = 916;
            presenter.PreferredMinimumHeight = 809;
        }
        var area=DisplayArea.GetFromWindowId(AppWindow.Id,DisplayAreaFallback.Nearest).WorkArea;
        AppWindow.Move(new Windows.Graphics.PointInt32(area.X+Math.Max(0,(area.Width-1120)/2),area.Y+Math.Max(0,(area.Height-800)/2)));
        PreviewLabel.Text = _runtime.Fixture ? "WinUI 3 · 검수용 예시" : _runtime.Observe ? "WinUI 3 · 운영 읽기 전용" : "WinUI 3 · 독립 시험 서버";
        BuildPages();
        BuildNavigation();
        Endpoint.Text = _runtime.Server.Endpoint;
        AutoStart.IsChecked = _runtime.Observe && _runtime.ProductionAutostart;
        ToolTipService.SetToolTip(AutoStart,"시험판에서는 기존 자동 시작 레지스트리를 변경하지 않습니다.");
        WorkProfile.SelectedIndex = ProfileIndex(_runtime.Observe?_runtime.ObservedProfile:_runtime.Config.WorkProfile);
        foreach (var rule in _runtime.Observe?_runtime.ObservedRules:_runtime.Config.GetPathRules()) _tables[3].AddRule(rule);
        if (_runtime.Fixture) _tables[3].AddRule(new PathAccessRule { Path=@"D:\Example\Projects",Read=true,Write=true });
        UpdateAuthority("compact");
        ApplyMode();
        SelectPage(0);
        _loading=false;
        _timer=DispatcherQueue.CreateTimer();
        _timer.Interval=TimeSpan.FromSeconds(5);
        _timer.Tick+=async(s,e)=>await RefreshAsync();
        Closed+=(s,e)=>{
            _closed=true; _timer.Stop(); _runtime.Dispose();
        };
        Root.Loaded+=async(s,e)=>{
            if (_runtime.VerifyObserver) { await VerifyObserverAsync(); return; }
            if (_runtime.Verify) { await VerifyAsync(); return; }
            if (_runtime.Fixture) {
                FillFixture();
                if (_runtime.CapturePath!=null)
                {
                    try { await CaptureAllAsync(); }
                    catch(Exception ex) {
                        Directory.CreateDirectory(_runtime.CapturePath);
                        File.WriteAllText(Path.Combine(_runtime.CapturePath,"capture-fail.txt"),ex.ToString());
                        PreviewLog.Write(ex.ToString());
                    }
                    finally { Close(); }
                }
                return;
            }
            await RefreshAsync(); _timer.Start();
        };
        PreviewLog.Write("WinUI native window initialized; mode="+(_runtime.Observe?"observe":_runtime.Fixture?"fixture":"sandbox"));
    }

    private void ApplyMode()
    {
        // Fixture captures show the native enabled state, but mutation
        // handlers still reject every fixture operation.
        var edit = !_runtime.Observe && (!_runtime.Fixture || _runtime.CapturePath != null);
        foreach(var b in new[]{StartButton,StopButton,RestartButton,RotateButton,RevealButton,CopyTokenButton}) b.IsEnabled=edit;
        WorkProfile.IsEnabled=edit;
        OwnerToken.Text=_runtime.Observe?"••••••••••••••••••••••••••••••••":new string('●',32);
        OwnerToken.IsReadOnly=true;
        Message.Text=_runtime.Observe?"운영 서버 조회 전용 · 제어 시험은 --sandbox로 실행":_runtime.Fixture?"검수용 예시 데이터 · 실제 서버와 무관":"독립 시험 서버 · 기존 운영 설정과 분리";
    }

    private void BuildNavigation()
    {
        var glyphs=new[]{"\uE8BD","\uE8AB","\uE7BA","\uEA18","\uE8A5"};
        for(int i=0;i<Titles.Length;i++)
        {
            int n=i;
            var g=new Grid{Height=42,ColumnSpacing=8};
            g.ColumnDefinitions.Add(new ColumnDefinition{Width=new GridLength(3)});
            g.ColumnDefinitions.Add(new ColumnDefinition{Width=new GridLength(1,GridUnitType.Star)});
            g.ColumnDefinitions.Add(new ColumnDefinition{Width=new GridLength(22)});
            _indicators[i]=new Border{Width=3,CornerRadius=new CornerRadius(2),Background=RecordTable.Brush("#62CDEE"),Margin=new Thickness(0,7,0,7),Opacity=0};
            g.Children.Add(_indicators[i]);
            var name=new TextBlock{Text=Titles[i],Margin=new Thickness(8,0,0,0),VerticalAlignment=VerticalAlignment.Center,FontSize=13};
            Grid.SetColumn(name,1);g.Children.Add(name);
            var icon=new FontIcon{Glyph=glyphs[i],FontFamily=new FontFamily("Segoe Fluent Icons"),FontSize=16,Foreground=RecordTable.Brush("#ACBAC6"),VerticalAlignment=VerticalAlignment.Center};
            Grid.SetColumn(icon,2);g.Children.Add(icon);
            _nav[i]=new Button{Content=g,Height=44,Padding=new Thickness(0,0,10,0),CornerRadius=new CornerRadius(4),
                BorderThickness=new Thickness(0),HorizontalAlignment=HorizontalAlignment.Stretch,HorizontalContentAlignment=HorizontalAlignment.Stretch,
                Background=new SolidColorBrush(Colors.Transparent)};
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(_nav[i],Titles[i]);
            _nav[i].Click+=(s,e)=>SelectPage(n);
            NavigationPanel.Children.Add(_nav[i]);
        }
    }

    private void BuildPages()
    {
        _tables[0]=new RecordTable(new[]{"이름","상태","세션 ID","사용자","최초 활동","최근 활동","호출 수","최근 도구","최근 반환","환경"},
            new[]{90,75,125,105,145,145,78,150,155,240});
        _tables[1]=new RecordTable(new[]{"IP","활성","최초 접속","최근 접속","요청 수","클라이언트"},new[]{110,55,145,145,70,300});
        _tables[2]=new RecordTable(new[]{"시각","수준","출처","작업","내용"},new[]{145,65,100,150,430});
        _tables[3]=new RecordTable(new[]{"디렉터리","읽기","쓰기"},new[]{560,85,85},true,!_runtime.Observe&&!_runtime.Fixture);
        string[] headings={"세션 목록","접속 목록","진단 기록","경로 권한","권위 문서"};
        for(int i=0;i<5;i++) {
            var g=_pages[i]=new Grid();
            g.RowDefinitions.Add(new RowDefinition{Height=new GridLength(30)});
            var title=new TextBlock{Text=headings[i],FontSize=14,FontWeight=Microsoft.UI.Text.FontWeights.SemiBold,VerticalAlignment=VerticalAlignment.Center};
            g.Children.Add(title);
            if(i==3 || i==4) {
                g.RowDefinitions.Add(new RowDefinition{Height=new GridLength(i==3?58:32)});
                var help=new TextBlock{Text=i==3?"목록 밖의 경로는 항상 허용합니다. 새 항목은 읽기·쓰기가 모두 허용되며, 제한할 권한을 끕니다. 둘 다 끄면 완전히 차단합니다. 중첩 경로는 가장 구체적인 규칙이 우선합니다.":"MCP 클라이언트에 전달되는 기본 권위 문서입니다. 읽기 전용입니다.",
                    Foreground=RecordTable.Brush("#B6C1CC"),TextWrapping=TextWrapping.Wrap,FontSize=12,VerticalAlignment=VerticalAlignment.Center};
                Grid.SetRow(help,1);g.Children.Add(help);
            }
            int contentRow=i>=3?2:1;
            g.RowDefinitions.Add(new RowDefinition{Height=new GridLength(1,GridUnitType.Star)});
            FrameworkElement content;
            if(i==4) {
                _authority=new TextBox{IsReadOnly=true,AcceptsReturn=true,TextWrapping=TextWrapping.Wrap,
                    FontFamily=new FontFamily("Cascadia Mono"),FontSize=12,CornerRadius=new CornerRadius(4),
                    VerticalAlignment=VerticalAlignment.Stretch,HorizontalAlignment=HorizontalAlignment.Stretch};
                ScrollViewer.SetVerticalScrollBarVisibility(_authority,ScrollBarVisibility.Auto);
                content=_authority;
            } else content=_tables[i];
            Grid.SetRow(content,contentRow);g.Children.Add(content);
            if(i==2 || i==3) {
                g.RowDefinitions.Add(new RowDefinition{Height=new GridLength(44)});
                var actions=new StackPanel{Orientation=Orientation.Horizontal,Spacing=6,VerticalAlignment=VerticalAlignment.Bottom};
                if(i==2) {
                    ActionButton(actions,"점검",async()=>await RunDiagnosticsAsync(),true,!_runtime.Fixture);
                    ActionButton(actions,"CSV 저장",SaveCsvAsync,false,true);
                    ActionButton(actions,"복사",()=>{CopyDiagnostic();return Task.CompletedTask;},false,true);
                    ActionButton(actions,"지우기",ClearDiagnosticsAsync,false,!_runtime.Observe&&!_runtime.Fixture);
                } else {
                    ActionButton(actions,"폴더 추가",AddRuleAsync,false,!_runtime.Observe&&!_runtime.Fixture);
                    ActionButton(actions,"선택 삭제",()=>{_tables[3].RemoveSelected();return Task.CompletedTask;},false,!_runtime.Observe&&!_runtime.Fixture);
                    ActionButton(actions,"저장 및 서버 재시작",SaveRulesAsync,true,!_runtime.Observe&&!_runtime.Fixture);
                }
                Grid.SetRow(actions,contentRow+1);g.Children.Add(actions);
            }
            g.Visibility=Visibility.Collapsed;PageHost.Children.Add(g);
        }
    }
    private TextBox _authority;
    private void ActionButton(StackPanel parent,string label,Func<Task> action,bool primary,bool enabled)
    {
        var b=new Button{Content=label,Height=32,Padding=new Thickness(14,3,14,3),IsEnabled=enabled,CornerRadius=new CornerRadius(4),FontSize=13};
        if(primary) b.Style=(Style)Root.Resources["Primary"];
        b.Click+=async(s,e)=>await GuardAsync(action);
        parent.Children.Add(b);
    }
    private void SelectPage(int page)
    {
        _page=page;PageTitle.Text=Titles[page];PageDescription.Text=Descriptions[page];
        for(int i=0;i<5;i++) {
            _pages[i].Visibility=i==page?Visibility.Visible:Visibility.Collapsed;
            _nav[i].Background=i==page?RecordTable.Brush("#2B343E"):new SolidColorBrush(Colors.Transparent);
            _indicators[i].Opacity=i==page?1:0;
        }
        bool shared=page!=4;
        ServerRow.Height=new GridLength(shared?180:0);
        MetricsRow.Height=new GridLength(shared?78:0);
        ServerCard.Visibility=Metrics.Visibility=Summary.Visibility=shared?Visibility.Visible:Visibility.Collapsed;
        RenderState();
    }

    private async Task RefreshAsync()
    {
        if(_refreshing||_closed||_runtime.Fixture) return;
        _refreshing=true;
        try {
            try { _state=await _runtime.Server.GetStateAsync(); }
            catch { _state=null; }
            if(!_closed) RenderState();
        } finally {_refreshing=false;}
    }
    private void RenderState()
    {
        if(_state==null) {
            _renderedDiagnostics=null;
            SetStatus("중지됨","#89939C");ChatsMetric.Text=ErrorsMetric.Text=WarningsMetric.Text="—";
            Summary.Text="작업 모드 · "+ProfileLabel(_runtime.Observe?_runtime.ObservedProfile:_runtime.Config.WorkProfile);
            foreach(var t in _tables.Take(3)) t?.ReplaceRows(Array.Empty<TableRow>());
            return;
        }
        SetStatus("실행 중","#63CBA0");
        ChatsMetric.Text=Json.Number(_state,"active_chat_sessions").ToString("N0");
        ErrorsMetric.Text=Json.Number(_state,"diagnostic_errors").ToString("N0");
        WarningsMetric.Text=Json.Number(_state,"diagnostic_warnings").ToString("N0");
        Summary.Text="작업 모드 · "+ProfileLabel(Json.Text(_state,"work_profile","balanced"));
        UpdateAuthority(Json.Text(_state,"tool_mode","compact"));
        long cutoff=DateTimeOffset.UtcNow.ToUnixTimeSeconds()-90;
        if(_page==0) _tables[0].ReplaceRows(Json.Array(_state,"chat_sessions").Select(Json.Map).Select(r=>{
            string id=Json.Text(r,"session_id"),name=Json.Text(r,"browser_title");
            string status=Json.Number(r,"in_flight")>0?"작업 중":Json.Number(r,"last_seen")>=cutoff?"최근 활동":"대기";
            string result=(Json.Text(r,"last_status")=="error"?"오류":"성공")+" · "+Json.Number(r,"last_result_chars").ToString("N0")+"자";
            if(Json.Flag(r,"last_truncated"))result+=" · 분할";
            if(Json.Number(r,"last_duration_ms")>0)result+=" · "+Json.Number(r,"last_duration_ms").ToString("N0")+"ms";
            return new TableRow(id,new object[]{string.IsNullOrWhiteSpace(name)?Json.Text(r,"label","채팅"):name,status,Tail(id,12),Tail(Json.Text(r,"subject"),10),
                Time(Json.Number(r,"first_seen")),Time(Json.Number(r,"last_seen")),Json.Number(r,"tool_calls"),Json.Text(r,"last_tool"),result,Json.Text(r,"user_agent")});
        }));
        else if(_page==1) _tables[1].ReplaceRows(Json.Array(_state,"connections").Select(Json.Map).Select(r=>new TableRow(Json.Text(r,"ip")+"\0"+Json.Text(r,"user_agent"),
            new object[]{Json.Text(r,"ip","-"),Json.Number(r,"last_seen")>=cutoff?"예":"아니오",Time(Json.Number(r,"first_seen")),Time(Json.Number(r,"last_seen")),Json.Number(r,"requests"),Json.Text(r,"user_agent")})));
        else if(_page==2) {
            var diagnostics=Json.Array(_state,"diagnostic_events");
            if(!ReferenceEquals(_renderedDiagnostics,diagnostics))
            {
                _tables[2].ReplaceRows(diagnostics.Select(Json.Map).Select(r=>new TableRow(Json.Number(r,"event_id").ToString(CultureInfo.InvariantCulture),
                    new object[]{Time(Json.Number(r,"timestamp")),Json.Text(r,"level") switch {"error"=>"오류","warning"=>"경고","info"=>"정보",var v=>v},Json.Text(r,"source"),Json.Text(r,"operation"),Json.Text(r,"message")})));
                _renderedDiagnostics=diagnostics;
            }
        }
    }

    private void UpdateAuthority(string mode)
    {
        mode=mode=="full"?"full":"compact";
        if(_authorityMode==mode || _authority==null)return;
        _authorityMode=mode;_authority.Text="도구 모드: "+mode+"\r\n\r\n"+AuthorityResources.Load(mode);
    }
    private void SetStatus(string text,string color){StatusText.Text=text;StatusDot.Fill=RecordTable.Brush(color);}
    private static string Time(long seconds)=>seconds>0?DateTimeOffset.FromUnixTimeSeconds(seconds).ToLocalTime().ToString("yyyy-MM-dd HH:mm:ss"):"-";
    private static string Tail(string value,int size)=>value.Length<=size?value:"..."+value[^size..];
    private static int ProfileIndex(string profile)=>profile=="fast"?0:profile=="safe"?2:1;
    private static string ProfileLabel(string profile)=>profile=="fast"?"속도 우선":profile=="safe"?"안정성 우선":"균형";
    private void Copy(string text,string message) {
        if(string.IsNullOrEmpty(text))return;
        var data=new DataPackage();data.SetText(text);Clipboard.SetContent(data);Message.Text=message;
    }
    private async Task GuardAsync(Func<Task> action)
    {
        if(_busy||_closed)return;
        _busy=true;
        try{await action();}
        catch(Exception ex){Message.Text=ex.Message;await DialogAsync("작업 실패",ex.Message);}
        finally{_busy=false;}
    }
    private async Task<bool> DialogAsync(string title,string message,bool confirm=false)
    {
        var text=new TextBlock{Text=message,TextWrapping=TextWrapping.Wrap,FontSize=13};
        var dialog=new ContentDialog{Title=title,Content=new ScrollViewer{Content=text,MaxHeight=380},XamlRoot=Root.XamlRoot,
            CloseButtonText=confirm?"취소":"확인",DefaultButton=ContentDialogButton.Close};
        if(confirm){dialog.PrimaryButtonText="계속";dialog.DefaultButton=ContentDialogButton.Close;}
        return await dialog.ShowAsync()==ContentDialogResult.Primary;
    }
    private void CopyEndpoint(object sender,RoutedEventArgs e)=>Copy(Endpoint.Text,"로컬 주소를 복사했습니다");
    private async void RotateToken(object sender,RoutedEventArgs e)=>await GuardAsync(async()=>{
        _runtime.RequireSandbox();
        if(!await DialogAsync("OAuth 암호 갱신","시험 서버에 사용할 새 암호를 생성할까요? 다음 재시작부터 적용됩니다.",true))return;
        _runtime.Config.RotateOwnerToken();_revealed=false;OwnerToken.Text=new string('●',32);RevealButton.Content="표시";Message.Text="시험 OAuth 암호를 갱신했습니다";
    });
    private void RevealToken(object sender,RoutedEventArgs e){
        if(_runtime.Observe||_runtime.Fixture)return;
        _revealed=!_revealed;OwnerToken.Text=_revealed?_runtime.Config.OwnerToken:new string('●',32);RevealButton.Content=_revealed?"숨김":"표시";
    }
    private void CopyToken(object sender,RoutedEventArgs e){if(!_runtime.Observe&&!_runtime.Fixture)Copy(_runtime.Config.OwnerToken,"시험 OAuth 암호를 복사했습니다");}
    private async Task WaitForServerAsync(){
        for(int i=0;i<50;i++){await RefreshAsync();if(_state!=null)return;await Task.Delay(200);}
        throw new TimeoutException("시험 서버 시작을 확인하지 못했습니다.");
    }
    private async void StartServer(object sender,RoutedEventArgs e)=>await GuardAsync(async()=>{
        _runtime.RequireSandbox();SetStatus("시작 중","#F3CE78");await Task.Run(_runtime.Start);await WaitForServerAsync();Message.Text="시험 서버 시작 완료";
    });
    private async void StopServer(object sender,RoutedEventArgs e)=>await GuardAsync(async()=>{
        _runtime.RequireSandbox();await Task.Run(_runtime.Stop);await RefreshAsync();Message.Text="시험 서버를 중지했습니다";
    });
    private async void RestartServer(object sender,RoutedEventArgs e)=>await GuardAsync(RestartAsync);
    private async Task RestartAsync(){
        _runtime.RequireSandbox();await Task.Run(_runtime.Stop);await Task.Run(_runtime.Start);await WaitForServerAsync();Message.Text="시험 서버를 재시작했습니다";
    }
    private async void ProfileChanged(object sender,SelectionChangedEventArgs e){
        if(_loading||_runtime.Observe||_runtime.Fixture)return;
        await GuardAsync(async()=>{_runtime.RequireSandbox();_runtime.Config.SetWorkProfile(new[]{"fast","balanced","safe"}[WorkProfile.SelectedIndex]);Message.Text="시험 작업 모드 저장 · 재시작 후 적용";await Task.CompletedTask;});
    }
    private async void CheckUpdate(object sender,RoutedEventArgs e)=>await GuardAsync(async()=>{
        // Stable ZIP has a strict ten-file contract. It must never overwrite
        // this independently versioned native WinUI experiment.
        using var updater=new ReleaseUpdater();
        var release=await updater.CheckAsync(new Version(0,9,28));
        await DialogAsync("업데이트 확인",release==null?"현재 안정판 기준 새 릴리스가 없습니다.\nWinUI 3 시험판의 설치 업데이트는 아직 지원하지 않습니다.":
            "안정판 "+release.Version.ToString(3)+"이 있습니다.\n안정판 ZIP은 WinUI 3 시험판에 설치하지 않습니다.");
    });
    private async Task RunDiagnosticsAsync(){
        var report=await _runtime.Server.GetDiagnosticsAsync();
        var lines=Json.Array(report,"checks").Select(Json.Map).Select(r=>(Json.Text(r,"status")=="ok"?"정상":"오류")+" · "+Json.Text(r,"name")+": "+Json.Text(r,"detail"));
        await DialogAsync("환경 점검","정상 "+Json.Number(report,"passed")+"개 · 오류 "+Json.Number(report,"failed")+"개\n\n"+string.Join("\n",lines));await RefreshAsync();
    }
    private async Task ClearDiagnosticsAsync(){
        _runtime.RequireSandbox();
        if(!await DialogAsync("진단 기록 삭제","독립 시험 서버의 진단 기록만 삭제합니다.",true))return;
        _runtime.RequireOwnedServer();
        await _runtime.Server.ClearDiagnosticsAsync();await RefreshAsync();Message.Text="시험 진단 기록 삭제 완료";
    }
    private void CopyDiagnostic(){if(_tables[2].Selected is TableRow row)Copy(row.AccessibleText,"진단 내용을 복사했습니다");}
    private void InitializePicker(object picker)=>WinRT.Interop.InitializeWithWindow.Initialize(picker,WinRT.Interop.WindowNative.GetWindowHandle(this));
    private async Task SaveCsvAsync(){
        var picker=new FileSavePicker{SuggestedFileName="webjk-diagnostics-"+DateTime.Now.ToString("yyyyMMdd-HHmmss")};
        picker.FileTypeChoices.Add("CSV 파일",new List<string>{".csv"});InitializePicker(picker);
        var file=await picker.PickSaveFileAsync();
        if(file!=null){DiagnosticCsv.Save(file.Path,_tables[2].Rows.Select(r=>r.Values));Message.Text="CSV 저장 완료 · "+_tables[2].Rows.Count+"건";}
    }
    private async Task AddRuleAsync(){
        _runtime.RequireSandbox();var picker=new FolderPicker();picker.FileTypeFilter.Add("*");InitializePicker(picker);
        var folder=await picker.PickSingleFolderAsync();if(folder!=null)_tables[3].AddRule(new PathAccessRule{Path=folder.Path,Read=true,Write=true});
    }
    private async Task SaveRulesAsync(){
        _runtime.RequireSandbox();
        if(!await DialogAsync("시험 접근 제한","시험 서버에 경로 권한을 저장하고 재시작합니다.",true))return;
        _runtime.Config.SetPathRules(_tables[3].GetRules());await RestartAsync();
    }

    private void FillFixture()
    {
        _state=new Dictionary<string,object>{{"active_chat_sessions",3},{"diagnostic_errors",2},{"diagnostic_warnings",18},{"work_profile","balanced"}};
        SetStatus("실행 중","#63CBA0");
        ChatsMetric.Text="3";ErrorsMetric.Text="2";WarningsMetric.Text="18";
        Summary.Text="작업 모드 · 균형";
        // Explicitly synthetic, never taken from the user's private sessions.
        var time=DateTimeOffset.UtcNow.ToUnixTimeSeconds();
        _state["chat_sessions"]=new object[]{
            new Dictionary<string,object>{{"session_id","fixture-chat-0001"},{"label","웹쫀쿠 개발"},{"last_seen",time},{"first_seen",time-600},{"in_flight",1},{"tool_calls",128},{"last_tool","read_text_files"},{"last_result_chars",1240},{"subject","local"},{"user_agent","테스트 클라이언트"}},
            new Dictionary<string,object>{{"session_id","fixture-chat-0002"},{"label","프로젝트 검토"},{"last_seen",time-10},{"first_seen",time-1200},{"tool_calls",42},{"last_tool","search_files"},{"subject","local"},{"user_agent","테스트 클라이언트"}},
            new Dictionary<string,object>{{"session_id","fixture-chat-0003"},{"label","파일 정리"},{"last_seen",time-200},{"first_seen",time-2200},{"tool_calls",16},{"last_tool","workflow_inspect"},{"subject","local"}}
        };
        _state["connections"]=new object[]{
            new Dictionary<string,object>{{"ip","127.0.0.1"},{"first_seen",time-600},{"last_seen",time},{"requests",128},{"user_agent","테스트 MCP client"}}
        };
        _state["diagnostic_events"]=new object[]{
            new Dictionary<string,object>{{"event_id",3},{"timestamp",time},{"level","warning"},{"source","MCP 도구"},{"operation","apply_patch"},{"message","예시: 패치 문맥을 다시 확인해 주세요."}},
            new Dictionary<string,object>{{"event_id",2},{"timestamp",time-40},{"level","error"},{"source","MCP 도구"},{"operation","search_files"},{"message","예시: 실제 저장 장애"}},
            new Dictionary<string,object>{{"event_id",1},{"timestamp",time-100},{"level","info"},{"source","서버"},{"operation","startup"},{"message","예시: 서버가 시작되었습니다."}}
        };
        SelectPage(0);
    }

    private async Task CaptureAllAsync()
    {
        Directory.CreateDirectory(_runtime.CapturePath);
        foreach(int width in new[]{900,1120,1440}){
            await ResizeContentAsync(width,800);
            for(int page=0;page<5;page++){
                SelectPage(page);await Task.Delay(180);
                if(Math.Abs(Root.ActualWidth-width)>1 || Math.Abs(Root.ActualHeight-800)>1 ||
                    _pages.Count(p=>p.Visibility==Visibility.Visible)!=1||PageTitle.Text!=Titles[page]||
                    (ServerCard.Visibility==Visibility.Visible)!=(page<4))throw new InvalidOperationException(
                        $"layout check: expected {width}x800; actual {Root.ActualWidth}x{Root.ActualHeight}; page={page}");
                if(width==1120){
                    var bitmap=new RenderTargetBitmap();await bitmap.RenderAsync(Root);var buffer=await bitmap.GetPixelsAsync();
                    var data=System.Runtime.InteropServices.WindowsRuntime.WindowsRuntimeBufferExtensions.ToArray(buffer);
                    var path=Path.Combine(_runtime.CapturePath,"page-"+page+".png");
                    var file=await StorageFile.GetFileFromPathAsync(EnsureFile(path));
                    using var stream=await file.OpenAsync(FileAccessMode.ReadWrite);
                    var encoder=await BitmapEncoder.CreateAsync(BitmapEncoder.PngEncoderId,stream);
                    encoder.SetPixelData(BitmapPixelFormat.Bgra8,BitmapAlphaMode.Premultiplied,(uint)bitmap.PixelWidth,(uint)bitmap.PixelHeight,96,96,data);
                    await encoder.FlushAsync();
                }
            }
        }
        PreviewLog.Write("Fixture 5 pages x 3 widths captured PASS");
        File.WriteAllText(Path.Combine(_runtime.CapturePath,"capture-pass.txt"),"5 pages × 3 widths PASS");
    }
    private async Task ResizeContentAsync(int width,int height)
    {
        var scale=Root.XamlRoot.RasterizationScale;
        AppWindow.ResizeClient(new Windows.Graphics.SizeInt32((int)Math.Round(width*scale),(int)Math.Round(height*scale)));
        for(int attempt=0;attempt<3;attempt++)
        {
            await Task.Delay(200);
            if(Math.Abs(Root.ActualWidth-width)<=1 && Math.Abs(Root.ActualHeight-height)<=1)return;
            var size=AppWindow.Size;
            AppWindow.Resize(new Windows.Graphics.SizeInt32(
                size.Width+(int)Math.Round((width-Root.ActualWidth)*scale),
                size.Height+(int)Math.Round((height-Root.ActualHeight)*scale)));
        }
        await Task.Delay(200);
    }
    private static string EnsureFile(string path){using(File.Create(path)){}return path;}

    private async Task VerifyAsync()
    {
        var report=_runtime.CapturePath??Path.Combine(PreviewLog.Root,"verify");
        Directory.CreateDirectory(report);
        bool started=false;
        try{
            _runtime.RequireSandbox();
            _runtime.Config.SetWorkProfile("safe");
            var old=_runtime.Config.OwnerToken;var next=_runtime.Config.RotateOwnerToken();
            if(old==next||next.Length<20)throw new Exception("OAuth rotation failed");
            _runtime.Config.SetPathRules(new[]{new PathAccessRule{Path=_runtime.DataDirectory,Read=true,Write=true}});
            var reloaded=new JsonStore(_runtime.DataDirectory);
            if(reloaded.WorkProfile!="safe"||reloaded.OwnerToken!=next||reloaded.GetPathRules().Length!=1)throw new Exception("config roundtrip");
            await Task.Run(_runtime.Start);started=true;await WaitForServerAsync();
            if(Json.Text(_state,"version")!="0.9.28")throw new Exception("unexpected server version");
            var diagnostic=await _runtime.Server.GetDiagnosticsAsync();
            if(!diagnostic.ContainsKey("checks"))throw new Exception("diagnostic response invalid");
            _runtime.RequireOwnedServer();
            await _runtime.Server.ClearDiagnosticsAsync();
            await Task.Run(_runtime.Stop);started=false;
            await Task.Run(_runtime.Start);started=true;await WaitForServerAsync();
            await Task.Run(_runtime.Stop);started=false;await RefreshAsync();
            if(_state!=null)throw new Exception("stop verification failed");
            DiagnosticCsv.Save(Path.Combine(report,"fixture.csv"),new[]{new[]{"date","경고","fixture","verify","값,\"인용\""}});
            if(_tables[0].ColumnCount!=10||_tables[1].ColumnCount!=6||_tables[2].ColumnCount!=5||_tables[3].ColumnCount!=3)throw new Exception("table schema mismatch");
            var sample=Enumerable.Range(0,10000).Select(i=>new TableRow("fixture-"+i,new object[]{"date","경고","fixture","verify",i})).ToArray();
            _tables[2].ReplaceRows(sample);
            _tables[2].SelectKey("fixture-5000");
            var inserted=new[]{new TableRow("new",new object[]{"date","오류","fixture","verify","new"})}.Concat(sample.Take(9999)).ToArray();
            _tables[2].ReplaceRows(inserted);
            if(_tables[2].Rows.Count!=10000||_tables[2].Selected?.Key!="fixture-5000"||
                !ReferenceEquals(_tables[2].Rows[5001],sample[5000]))throw new Exception("large table retention failed");
            _tables[2].ReplaceRows(Array.Empty<TableRow>());
            File.WriteAllText(Path.Combine(report,"verify-pass.txt"),"Actual sandbox start, state, diagnostic check/clear, restart, stop, config/profile/OAuth/rules, CSV and 10000-row retention PASS");
        }catch(Exception ex){File.WriteAllText(Path.Combine(report,"verify-fail.txt"),ex.ToString());PreviewLog.Write(ex.ToString());}
        finally{if(started){try{await Task.Run(_runtime.Stop);}catch(Exception ex){PreviewLog.Write(ex.Message);}}Close();}
    }
    private async Task VerifyObserverAsync()
    {
        var report=_runtime.CapturePath??Path.Combine(PreviewLog.Root,"observer-check");
        Directory.CreateDirectory(report);
        try {
            bool rejected=false;
            try{_runtime.RequireSandbox();}catch(InvalidOperationException){rejected=true;}
            if(!rejected||StartButton.IsEnabled||StopButton.IsEnabled||RestartButton.IsEnabled||
                CopyTokenButton.IsEnabled||RotateButton.IsEnabled||WorkProfile.IsEnabled||AutoStart.IsEnabled)
                throw new InvalidOperationException("observer mutation guard failed");
            await RefreshAsync();
            if(_state==null||Json.Text(_state,"version")!="0.9.28")throw new InvalidOperationException("live state unavailable");
            for(int i=0;i<5;i++)SelectPage(i);
            File.WriteAllText(Path.Combine(report,"observer-pass.txt"),"Actual production status read; mutation guards enabled; all pages PASS");
        }catch(Exception ex){File.WriteAllText(Path.Combine(report,"observer-fail.txt"),ex.ToString());}
        finally{Close();}
    }
}
