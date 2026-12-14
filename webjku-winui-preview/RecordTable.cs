using System.Collections.ObjectModel;
using System.Collections.Specialized;
using System.ComponentModel;
using System.Globalization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Markup;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI;
using Windows.UI;
using WebJku;

namespace WebJku.WinUI;

// The original full-width columns are retained. Native ListView virtualization
// keeps large diagnostic histories from creating thousands of visual rows.
internal sealed class TableRow
{
    private static readonly SolidColorBrush ErrorBrush = RecordTable.Brush("#F19494");
    private static readonly SolidColorBrush WarningBrush = RecordTable.Brush("#F3CE78");
    private static readonly SolidColorBrush ActiveBrush = RecordTable.Brush("#62CDEE");
    private static readonly SolidColorBrush NormalBrush = RecordTable.Brush("#EFF3F6");
    public string Key { get; }
    public string[] Values { get; }
    public PathAccessRule Rule { get; }
    public string AccessibleText => string.Join(" · ", Values);
    public bool Read { get => Rule?.Read ?? false; set { if (Rule != null) Rule.Read = value; } }
    public bool Write { get => Rule?.Write ?? false; set { if (Rule != null) Rule.Write = value; } }
    public SolidColorBrush StatusBrush { get; }
    public TableRow(string key, IEnumerable<object> values, PathAccessRule rule = null)
    {
        Key = key;
        Values = values.Select(v => Convert.ToString(v, CultureInfo.InvariantCulture) ?? "").ToArray();
        Rule = rule;
        var status = Values.Length > 1 ? Values[1] : "";
        StatusBrush = status switch {
            "오류" => ErrorBrush, "경고" => WarningBrush,
            "작업 중" or "최근 활동" or "예" => ActiveBrush, _ => NormalBrush
        };
    }
}

internal sealed class RecordTable : Grid
{
    private readonly ListView _list = new();
    private sealed class RowsCollection : ObservableCollection<TableRow>
    {
        internal void Reset(IEnumerable<TableRow> rows)
        {
            Items.Clear();
            foreach(var row in rows) Items.Add(row);
            OnPropertyChanged(new PropertyChangedEventArgs(nameof(Count)));
            OnPropertyChanged(new PropertyChangedEventArgs("Item[]"));
            OnCollectionChanged(new NotifyCollectionChangedEventArgs(NotifyCollectionChangedAction.Reset));
        }
    }
    private readonly RowsCollection _rows = new();
    private readonly string[] _headers;
    private readonly int[] _widths;
    private readonly bool _rules;
    private readonly Border _header;
    private readonly ScrollViewer _horizontal;
    internal IReadOnlyList<TableRow> Rows => _rows;
    internal TableRow Selected => _list.SelectedItem as TableRow;
    internal int ColumnCount => _headers.Length;
    internal void SelectKey(string key) => _list.SelectedItem=_rows.FirstOrDefault(r=>r.Key==key);

    internal RecordTable(string[] headers, int[] widths, bool rules = false, bool editable = false)
    {
        _headers = headers;
        _widths = widths;
        _rules = rules;
        var total = widths.Sum();
        var header = new Grid { Height = 31, Background = Brush("#303942") };
        for (var i = 0; i < headers.Length; i++)
        {
            header.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(widths[i]) });
            var cell = new Border { BorderBrush = Brush("#47515B"), BorderThickness = new Thickness(0,0,1,1) };
            cell.Child = new TextBlock { Text = headers[i], FontSize = 12, FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
                Foreground = Brush("#D4DFE7"), Margin = new Thickness(9,0,5,0), VerticalAlignment = VerticalAlignment.Center };
            Grid.SetColumn(cell,i); header.Children.Add(cell);
        }
        _header = new Border { Child = header };
        var content = new Grid { Width = total, Background = Brush("#262D34") };
        content.RowDefinitions.Add(new RowDefinition { Height = new GridLength(31) });
        content.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
        content.Children.Add(_header);
        _list.ItemsSource = _rows;
        _list.SelectionMode = ListViewSelectionMode.Single;
        _list.IsItemClickEnabled = false;
        _list.HorizontalContentAlignment = HorizontalAlignment.Stretch;
        _list.ItemContainerStyle = (Style)XamlReader.Load(
            @"<Style xmlns=""http://schemas.microsoft.com/winfx/2006/xaml/presentation"" TargetType=""ListViewItem"">
                <Setter Property=""MinHeight"" Value=""30""/><Setter Property=""Height"" Value=""30""/>
                <Setter Property=""Padding"" Value=""0""/><Setter Property=""Margin"" Value=""0""/>
                <Setter Property=""HorizontalContentAlignment"" Value=""Stretch""/>
              </Style>");
        _list.ItemTemplate = CreateTemplate(editable);
        ScrollViewer.SetHorizontalScrollMode(_list, ScrollMode.Disabled);
        ScrollViewer.SetHorizontalScrollBarVisibility(_list, ScrollBarVisibility.Disabled);
        ScrollViewer.SetVerticalScrollBarVisibility(_list, ScrollBarVisibility.Auto);
        Grid.SetRow(_list,1); content.Children.Add(_list);
        _horizontal = new ScrollViewer {
            HorizontalScrollMode = ScrollMode.Enabled,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Auto,
            VerticalScrollMode = ScrollMode.Disabled,
            VerticalScrollBarVisibility = ScrollBarVisibility.Disabled,
            Content = content
        };
        Children.Add(_horizontal);
        // Constrain the inner vertical list to the viewport; only the outer
        // horizontal scrollbar moves the header and rows together.
        SizeChanged += (s,e) => {
            content.Width = Math.Max(total, e.NewSize.Width);
            content.Height = Math.Max(0,e.NewSize.Height - (total > e.NewSize.Width ? 14 : 0));
        };
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(_list,string.Join(", ",headers));
    }

    private DataTemplate CreateTemplate(bool editable)
    {
        var columns = string.Concat(_widths.Select(w => $"<ColumnDefinition Width=\"{w}\"/>"));
        var cells = new System.Text.StringBuilder();
        for (var i = 0; i < _headers.Length; i++)
        {
            if (_rules && i > 0)
            {
                cells.Append($"<CheckBox Grid.Column=\"{i}\" IsChecked=\"{{Binding {(i==1?"Read":"Write")}, Mode=TwoWay}}\" IsEnabled=\"{editable}\" MinWidth=\"0\" Padding=\"0\" HorizontalAlignment=\"Center\" VerticalAlignment=\"Center\" AutomationProperties.Name=\"{(i==1?"읽기 허용":"쓰기 허용")}\"/>");
            }
            else
            {
                var foreground = i == 1 ? "{Binding StatusBrush}" : "#EFF3F6";
                cells.Append($"<TextBlock Grid.Column=\"{i}\" Text=\"{{Binding Values[{i}]}}\" Foreground=\"{foreground}\" FontSize=\"12\" Margin=\"9,0,6,0\" VerticalAlignment=\"Center\" TextTrimming=\"CharacterEllipsis\" ToolTipService.ToolTip=\"{{Binding Values[{i}]}}\"/>");
            }
        }
        var markup = "<DataTemplate xmlns=\"http://schemas.microsoft.com/winfx/2006/xaml/presentation\">" +
            "<Border BorderBrush=\"#3A434D\" BorderThickness=\"0,0,0,1\" Height=\"30\">" +
            "<Grid><Grid.ColumnDefinitions>" + columns + "</Grid.ColumnDefinitions>" + cells + "</Grid></Border></DataTemplate>";
        return (DataTemplate)XamlReader.Load(markup);
    }

    internal void ReplaceRows(IEnumerable<TableRow> values)
    {
        var next = values.ToArray();
        var selected = Selected?.Key;
        // Retain the native scroll position and selection on unchanged refresh.
        if (_rows.Count == next.Length && _rows.Zip(next).All(p =>
            p.First.Key == p.Second.Key && p.First.Values.SequenceEqual(p.Second.Values))) return;
        // Stable rows are updated in place, without recreating the entire
        // visual collection on each five-second refresh.
        if(_rows.Count==0||next.Length==0){_rows.Reset(next);return;}
        int common=Math.Min(_rows.Count,next.Length);
        if(Enumerable.Range(0,common).All(i=>_rows[i].Key==next[i].Key))
        {
            for(int i=0;i<common;i++)
                if(!_rows[i].Values.SequenceEqual(next[i].Values)) _rows[i]=next[i];
            for(int i=_rows.Count-1;i>=next.Length;i--) _rows.RemoveAt(i);
            for(int i=common;i<next.Length;i++) _rows.Add(next[i]);
        }
        else
        {
            // Diagnostics are newest-first; preserve overlapping records.
            int shift=next.Length>0&&_rows.Count>0?Array.FindIndex(next,r=>r.Key==_rows[0].Key):-1;
            int overlap=shift<0?0:Math.Min(_rows.Count,next.Length-shift);
            if(overlap>0 && Enumerable.Range(0,overlap).All(i=>_rows[i].Key==next[i+shift].Key))
            {
                for(int i=_rows.Count-1;i>=overlap;i--)_rows.RemoveAt(i);
                for(int i=0;i<shift;i++)_rows.Insert(i,next[i]);
                for(int i=shift;i<next.Length;i++)
                    if(i>=_rows.Count)_rows.Add(next[i]);
                    else if(!_rows[i].Values.SequenceEqual(next[i].Values))_rows[i]=next[i];
            }
            else
            {
                _rows.Reset(next);
            }
        }
        if (selected != null) _list.SelectedItem = _rows.FirstOrDefault(r => r.Key == selected);
    }

    internal void AddRule(PathAccessRule rule)
    {
        var existing = _rows.FirstOrDefault(r => string.Equals(r.Key,rule.Path,StringComparison.OrdinalIgnoreCase));
        if (existing != null) { _list.SelectedItem = existing; return; }
        var row = new TableRow(rule.Path, new object[] {rule.Path,rule.Read,rule.Write},rule);
        _rows.Add(row); _list.SelectedItem = row;
    }
    internal void RemoveSelected() { if (Selected != null) _rows.Remove(Selected); }
    internal PathAccessRule[] GetRules() => _rows.Where(r=>r.Rule != null).Select(r=>r.Rule).ToArray();
    internal static SolidColorBrush Brush(string hex) {
        var s=hex.TrimStart('#');
        return new SolidColorBrush(Color.FromArgb(255,Convert.ToByte(s[..2],16),Convert.ToByte(s[2..4],16),Convert.ToByte(s[4..6],16)));
    }
}
