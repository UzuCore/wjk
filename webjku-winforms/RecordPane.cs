using System;
using System.Drawing;
using System.Linq;
using System.Windows.Forms;

namespace WebJku
{
    // A native master/detail view over the original data grid. All columns
    // and values remain available for copy/export and the full-table view.
    internal sealed class RecordPane : TableLayoutPanel
    {
        private readonly DataGridView _grid;
        private readonly string[] _headings;
        private readonly int[] _widths;
        private readonly int _primary;
        private readonly int _secondary;
        private readonly int _status;
        private readonly RichTextBox _details = new RichTextBox();
        private readonly Label _title = new Label();
        private readonly Label _count = new Label();
        private readonly TextBox _search = new TextBox();
        private readonly Button _view;
        private readonly Control _detailPane;
        private readonly Font _listTitleFont;
        private readonly Font _listSubtitleFont;
        private readonly Font _detailLabelFont;
        private readonly Font _detailValueFont;
        private string[] _previousValues;
        private bool _fullTable;
        private int _refreshDepth;
        private bool _selectInitial;

        internal RecordPane(DataGridView grid, string title, int primary, int secondary, int status)
        {
            _grid = grid;
            _primary = primary;
            _secondary = secondary;
            _status = status;
            _headings = grid.Columns.Cast<DataGridViewColumn>().Select(c => c.HeaderText).ToArray();
            _widths = grid.Columns.Cast<DataGridViewColumn>().Select(c => c.Width).ToArray();
            _listTitleFont = new Font("맑은 고딕", 9F, FontStyle.Bold);
            _listSubtitleFont = new Font("맑은 고딕", 8F);
            _detailLabelFont = new Font("맑은 고딕", 8.5F, FontStyle.Bold);
            _detailValueFont = new Font("맑은 고딕", 9.5F);
            Dock = DockStyle.Fill;
            Margin = new Padding(0);
            ColumnCount = 2;
            RowCount = 1;
            BackColor = DashboardTheme.Divider;
            ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 42));
            ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 58));
            RowStyles.Add(new RowStyle(SizeType.Percent, 100));

            var list = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = new Padding(0, 0, 1, 0),
                ColumnCount = 1, RowCount = 4, BackColor = DashboardTheme.Inbox };
            list.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            list.RowStyles.Add(new RowStyle(SizeType.Absolute, 38));
            list.RowStyles.Add(new RowStyle(SizeType.Absolute, 36));
            list.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            list.RowStyles.Add(new RowStyle(SizeType.Absolute, 26));

            var header = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2, RowCount = 1,
                Margin = new Padding(0), Padding = new Padding(9, 0, 6, 0), BackColor = DashboardTheme.Inbox };
            header.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 88));
            header.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            header.Controls.Add(new Label { Text = title, Dock = DockStyle.Fill, Margin = new Padding(0),
                Font = _listTitleFont, ForeColor = DashboardTheme.Ink, AutoEllipsis = true,
                TextAlign = ContentAlignment.MiddleLeft }, 0, 0);
            _view = new DashboardButton { Name = "recordViewToggle", Text = "전체 표", AccessibleName = "전체 표와 상세 보기 전환",
                Dock = DockStyle.Fill, Margin = new Padding(0, 5, 0, 5), Font = _listSubtitleFont };
            _view.Click += (sender, args) => SetFullTable(!_fullTable);
            header.Controls.Add(_view, 1, 0);
            list.Controls.Add(header, 0, 0);

            var find = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 3, RowCount = 1,
                Margin = new Padding(7, 0, 7, 5), BackColor = DashboardTheme.Inbox };
            find.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 35));
            find.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            find.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 48));
            find.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            find.Controls.Add(new Label { Text = "검색", Dock = DockStyle.Fill, Margin = new Padding(0),
                ForeColor = DashboardTheme.Muted, TextAlign = ContentAlignment.MiddleCenter }, 0, 0);
            _search.Name = "recordSearch";
            _search.AccessibleName = "목록 검색";
            _search.BorderStyle = BorderStyle.None;
            _search.Font = _listSubtitleFont;
            _search.BackColor = DashboardTheme.Surface;
            _search.ForeColor = DashboardTheme.Ink;
            _search.Dock = DockStyle.Fill;
            _search.AutoSize = false;
            var searchFrame = new FlatInputPanel(DashboardTheme.Border, new Padding(6, 5, 6, 4)) {
                BackColor = DashboardTheme.Surface, Dock = DockStyle.Fill, Margin = new Padding(2, 2, 3, 2) };
            searchFrame.Controls.Add(_search);
            find.Controls.Add(searchFrame, 1, 0);
            var next = new DashboardButton { Name = "recordFindNext", Text = "찾기", AccessibleName = "다음 검색 결과",
                Dock = DockStyle.Fill, Margin = new Padding(1, 2, 0, 2), Font = _listSubtitleFont };
            next.Click += (sender, args) => FindNext();
            _search.KeyDown += (sender, args) => {
                if (args.KeyCode != Keys.Enter) return;
                args.SuppressKeyPress = true;
                FindNext();
            };
            find.Controls.Add(next, 2, 0);
            list.Controls.Add(find, 0, 1);

            grid.Margin = new Padding(0);
            grid.BackgroundColor = DashboardTheme.Inbox;
            grid.CellPainting += PaintListCell;
            grid.SelectionChanged += (sender, args) => RefreshDetail();
            grid.CurrentCellChanged += (sender, args) => RefreshDetail();
            grid.CellValueChanged += (sender, args) => {
                if (grid.CurrentRow != null && args.RowIndex == grid.CurrentRow.Index) RefreshDetail();
            };
            grid.DefaultCellStyle.BackColor = DashboardTheme.Inbox;
            grid.AlternatingRowsDefaultCellStyle.BackColor = DashboardTheme.Inbox;
            grid.DefaultCellStyle.SelectionBackColor = DashboardTheme.ListSelection;
            grid.DefaultCellStyle.SelectionForeColor = DashboardTheme.Ink;
            list.Controls.Add(grid, 0, 2);
            _count.Dock = DockStyle.Fill;
            _count.Margin = new Padding(8, 0, 0, 0);
            _count.ForeColor = DashboardTheme.Muted;
            _count.Font = _listSubtitleFont;
            _count.TextAlign = ContentAlignment.MiddleLeft;
            list.Controls.Add(_count, 0, 3);
            Controls.Add(list, 0, 0);

            var detail = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 1, RowCount = 3,
                Margin = new Padding(0), Padding = new Padding(16, 0, 16, 10), BackColor = DashboardTheme.Surface };
            detail.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            detail.RowStyles.Add(new RowStyle(SizeType.Absolute, 30));
            detail.RowStyles.Add(new RowStyle(SizeType.Absolute, 37));
            detail.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            detail.Controls.Add(new Label { Text = "상세 정보", Dock = DockStyle.Fill, Margin = new Padding(0),
                ForeColor = DashboardTheme.Muted, Font = _listSubtitleFont, TextAlign = ContentAlignment.MiddleLeft }, 0, 0);
            _title.Name = "recordDetailTitle";
            _title.Dock = DockStyle.Fill;
            _title.Margin = new Padding(0, 0, 0, 6);
            _title.ForeColor = DashboardTheme.Ink;
            _title.Font = new Font("맑은 고딕", 13F, FontStyle.Bold);
            _title.AutoEllipsis = true;
            _title.TextAlign = ContentAlignment.MiddleLeft;
            _title.Paint += (sender, args) => {
                using (var pen = new Pen(DashboardTheme.Divider))
                    args.Graphics.DrawLine(pen, 0, _title.Height - 1, _title.Width - 1, _title.Height - 1);
            };
            detail.Controls.Add(_title, 0, 1);
            _details.Name = "recordDetailText";
            _details.AccessibleName = "선택한 기록의 전체 내용";
            _details.Dock = DockStyle.Fill;
            _details.Margin = new Padding(0, 4, 0, 0);
            _details.BorderStyle = BorderStyle.None;
            _details.ReadOnly = true;
            _details.DetectUrls = false;
            _details.BackColor = DashboardTheme.Surface;
            _details.ForeColor = DashboardTheme.Ink;
            _details.Font = _detailValueFont;
            _details.ScrollBars = RichTextBoxScrollBars.Vertical;
            detail.Controls.Add(_details, 0, 2);
            _detailPane = detail;
            Controls.Add(detail, 1, 0);
            grid.RowsAdded += (sender, args) => UpdateCount();
            grid.RowsRemoved += (sender, args) => { UpdateCount(); RefreshDetail(); };
            SetFullTable(false);
            RefreshDetail();
        }

        internal void SetFullTable(bool value)
        {
            _fullTable = value;
            _grid.SuspendLayout();
            try
            {
                // Keep the selected row and all data. Set a visible current
                // cell before hiding a previously selected column.
                if (_grid.CurrentCell != null && !value && _grid.CurrentCell.ColumnIndex > 1)
                    _grid.CurrentCell = _grid.CurrentRow.Cells[0];
                for (int i = 0; i < _grid.Columns.Count; i++)
                {
                    var column = _grid.Columns[i];
                    column.AutoSizeMode = DataGridViewAutoSizeColumnMode.None;
                    column.HeaderText = _headings[i];
                    column.Width = _widths[i];
                    column.Visible = value || i < 2;
                }
                if (!value)
                {
                    _grid.Columns[0].HeaderText = _status == 1 && _primary == 3 ? "작업 / 시각" : _headings[0];
                    _grid.Columns[0].AutoSizeMode = DataGridViewAutoSizeColumnMode.Fill;
                    _grid.Columns[1].Width = 68;
                }
                _grid.RowTemplate.Height = value ? 30 : 49;
                foreach (DataGridViewRow row in _grid.Rows) row.Height = _grid.RowTemplate.Height;
                ColumnStyles[0].Width = value ? 100 : 42;
                ColumnStyles[1].Width = value ? 0 : 58;
                _detailPane.Visible = !value;
                _view.Text = value ? "상세 보기" : "전체 표";
            }
            finally { _grid.ResumeLayout(); }
            _grid.Invalidate();
            PerformLayout();
            RefreshDetail();
        }

        private void UpdateCount()
        {
            if (_refreshDepth > 0 || IsDisposed || Disposing || _count.IsDisposed || _grid.IsDisposed) return;
            var label = "전체 " + _grid.Rows.Count.ToString("N0") + "건";
            if (_count.Text != label) _count.Text = label;
        }

        internal bool FindNext()
        {
            string query = _search.Text.Trim();
            if (query.Length == 0) { UpdateCount(); return false; }
            int count = _grid.Rows.Count;
            int start = _grid.CurrentRow == null ? 0 : (_grid.CurrentRow.Index + 1) % Math.Max(1, count);
            for (int step = 0; step < count; step++)
            {
                var row = _grid.Rows[(start + step) % count];
                if (!row.Cells.Cast<DataGridViewCell>().Any(c =>
                    Convert.ToString(c.Value).IndexOf(query, StringComparison.CurrentCultureIgnoreCase) >= 0)) continue;
                _grid.ClearSelection();
                _grid.CurrentCell = row.Cells[0];
                row.Selected = true;
                if (!row.Displayed) _grid.FirstDisplayedScrollingRowIndex = row.Index;
                RefreshDetail();
                return true;
            }
            _count.Text = "검색 결과 없음 · 전체 " + count.ToString("N0") + "건";
            return false;
        }

        private void PaintListCell(object sender, DataGridViewCellPaintingEventArgs args)
        {
            if (_fullTable || args.RowIndex < 0 || args.ColumnIndex != 0) return;
            var row = _grid.Rows[args.RowIndex];
            var bounds = args.CellBounds;
            bool selected = row.Selected;
            var bg = selected ? DashboardTheme.ListSelection : DashboardTheme.Inbox;
            using (var brush = new SolidBrush(bg)) args.Graphics.FillRectangle(brush, bounds);
            var flags = TextFormatFlags.Left | TextFormatFlags.VerticalCenter |
                TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis | TextFormatFlags.NoPrefix;
            TextRenderer.DrawText(args.Graphics, Convert.ToString(row.Cells[_primary].Value), _listTitleFont,
                new Rectangle(bounds.X + 9, bounds.Y + 5, Math.Max(1, bounds.Width - 16), 20),
                DashboardTheme.Ink, flags);
            TextRenderer.DrawText(args.Graphics, Convert.ToString(row.Cells[_secondary].Value), _listSubtitleFont,
                new Rectangle(bounds.X + 9, bounds.Y + 25, Math.Max(1, bounds.Width - 16), 17),
                selected ? DashboardTheme.Ink : DashboardTheme.Muted, flags);
            using (var pen = new Pen(DashboardTheme.Divider))
                args.Graphics.DrawLine(pen, bounds.Left, bounds.Bottom - 1, bounds.Right, bounds.Bottom - 1);
            if (selected && _grid.Focused && _grid.CurrentCellAddress == new Point(args.ColumnIndex, args.RowIndex))
                ControlPaint.DrawFocusRectangle(args.Graphics, Rectangle.Inflate(bounds, -2, -2), DashboardTheme.Ink, bg);
            args.Handled = true;
        }

        internal void RefreshDetail()
        {
            if (_refreshDepth > 0 || IsDisposed || Disposing || _grid.IsDisposed || _details.IsDisposed) return;
            UpdateCount();
            var row = _grid.CurrentRow;
            if (row == null || row.IsNewRow || !row.Selected)
            {
                if (_previousValues == null && _title.Text == "선택한 기록 없음") return;
                _previousValues = null;
                _title.Text = "선택한 기록 없음";
                _details.Text = "목록에서 항목을 선택하면 세부 내용이 표시됩니다.";
                return;
            }
            var values = row.Cells.Cast<DataGridViewCell>().Select(cell => Convert.ToString(cell.Value)).ToArray();
            if (_previousValues != null && _previousValues.SequenceEqual(values)) return;
            _previousValues = values;
            _title.Text = string.IsNullOrWhiteSpace(values[_primary]) ? "상세 정보" : values[_primary];
            _details.SuspendLayout();
            try
            {
                _details.Clear();
                // Compact key/value metadata. Long message and environment
                // fields retain their own full-width paragraph and wrapping.
                for (int i = 0; i < _headings.Length; i++)
                {
                    bool block = _headings[i] == "내용" || _headings[i] == "환경" || _headings[i] == "클라이언트";
                    _details.SelectionStart = _details.TextLength;
                    _details.SelectionIndent = 0;
                    _details.SelectionHangingIndent = block ? 0 : 110;
                    _details.SelectionTabs = new[] { 110 };
                    _details.SelectionFont = _detailLabelFont;
                    _details.SelectionColor = DashboardTheme.Muted;
                    _details.AppendText(_headings[i] + (block ? Environment.NewLine : "\t"));
                    _details.SelectionFont = _detailValueFont;
                    _details.SelectionColor = i == _status && values[i] == "오류" ? DashboardTheme.Red :
                        i == _status && values[i] == "경고" ? DashboardTheme.Amber :
                        DashboardTheme.Ink;
                    _details.AppendText((string.IsNullOrEmpty(values[i]) ? "—" : values[i]) +
                        Environment.NewLine + (block ? Environment.NewLine : ""));
                }
                _details.Select(0, 0);
                _details.ScrollToCaret();
            }
            finally { _details.ResumeLayout(); }
        }

        internal static RecordPane ForGrid(DataGridView grid)
        {
            for (Control parent = grid.Parent; parent != null; parent = parent.Parent)
                if (parent is RecordPane pane) return pane;
            return null;
        }

        internal void BeginDataRefresh()
        {
            if (_refreshDepth++ == 0) _selectInitial = _grid.Rows.Count == 0;
        }

        internal void EndDataRefresh()
        {
            if (--_refreshDepth != 0) return;
            if (IsDisposed || Disposing || _grid.IsDisposed) return;
            if (_selectInitial && _grid.Rows.Count > 0 &&
                (_grid.CurrentRow == null || !_grid.CurrentRow.Selected))
            {
                _grid.CurrentCell = _grid.Rows[0].Cells[0];
                _grid.Rows[0].Selected = true;
            }
            RefreshDetail();
        }

        protected override void Dispose(bool disposing)
        {
            base.Dispose(disposing);
            if (disposing)
            {
                _listTitleFont.Dispose();
                _listSubtitleFont.Dispose();
                _detailLabelFont.Dispose();
                _detailValueFont.Dispose();
            }
        }
    }
}
