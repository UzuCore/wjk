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
        private readonly int _timestamp;
        private readonly int _bodyField;
        private readonly RichTextBox _body = new RichTextBox();
        private readonly Label _metadata = new Label();
        private readonly Label _metadataTime = new Label();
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

        internal RecordPane(DataGridView grid, string title, int primary, int secondary, int status, int timestamp, int bodyField)
        {
            _grid = grid;
            _primary = primary;
            _secondary = secondary;
            _status = status;
            _timestamp = timestamp;
            _bodyField = bodyField;
            _headings = grid.Columns.Cast<DataGridViewColumn>().Select(c => c.HeaderText).ToArray();
            _widths = grid.Columns.Cast<DataGridViewColumn>().Select(c => c.Width).ToArray();
            _listTitleFont = new Font("맑은 고딕", 9F);
            _listSubtitleFont = new Font("맑은 고딕", 8F);
            _detailLabelFont = new Font("맑은 고딕", 8.5F, FontStyle.Bold);
            _detailValueFont = new Font("맑은 고딕", 9F);
            Dock = DockStyle.Fill;
            Margin = new Padding(0);
            ColumnCount = 2;
            RowCount = 1;
            BackColor = DashboardTheme.Divider;
            ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 34));
            ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 66));
            RowStyles.Add(new RowStyle(SizeType.Percent, 100));

            var list = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = new Padding(0, 0, 1, 0),
                ColumnCount = 1, RowCount = 4, BackColor = DashboardTheme.Inbox };
            list.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            list.RowStyles.Add(new RowStyle(SizeType.Absolute, 56));
            list.RowStyles.Add(new RowStyle(SizeType.Absolute, 42));
            list.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            list.RowStyles.Add(new RowStyle(SizeType.Absolute, 26));

            var header = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2, RowCount = 1,
                Margin = new Padding(0), Padding = new Padding(12, 0, 10, 0), BackColor = DashboardTheme.Field };
            header.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 88));
            header.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            header.Controls.Add(new Label { Text = title, Dock = DockStyle.Fill, Margin = new Padding(0),
                Font = _listTitleFont, ForeColor = DashboardTheme.Ink, AutoEllipsis = true,
                TextAlign = ContentAlignment.MiddleLeft }, 0, 0);
            _view = new DashboardButton { Name = "recordViewToggle", Text = "전체 표", AccessibleName = "전체 표와 상세 보기 전환", Quiet = true,
                Dock = DockStyle.Fill, Margin = new Padding(0, 14, 0, 14), Font = _listSubtitleFont };
            _view.Click += (sender, args) => SetFullTable(!_fullTable);
            header.Controls.Add(_view, 1, 0);
            list.Controls.Add(header, 0, 0);

            var find = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 3, RowCount = 1,
                Margin = new Padding(7, 3, 7, 7), BackColor = DashboardTheme.Inbox };
            find.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 35));
            find.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            find.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 48));
            find.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            var searchIcon = new Label { Dock = DockStyle.Fill, Margin = new Padding(0), AccessibleName = "검색" };
            searchIcon.Paint += (sender, args) =>
            {
                args.Graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
                using (var pen = new Pen(DashboardTheme.Muted, 1.4F))
                {
                    int x = (searchIcon.Width - 15) / 2, y = (searchIcon.Height - 15) / 2;
                    args.Graphics.DrawEllipse(pen, x, y, 10, 10);
                    args.Graphics.DrawLine(pen, x + 8, y + 8, x + 14, y + 14);
                }
            };
            find.Controls.Add(searchIcon, 0, 0);
            _search.Name = "recordSearch";
            _search.AccessibleName = "목록 검색";
            _search.BorderStyle = BorderStyle.None;
            _search.Font = _listSubtitleFont;
            _search.BackColor = DashboardTheme.Inbox;
            _search.ForeColor = DashboardTheme.Ink;
            _search.Dock = DockStyle.Fill;
            _search.AutoSize = false;
            var searchFrame = new Panel {
                BackColor = DashboardTheme.Inbox, Dock = DockStyle.Fill, Margin = new Padding(0, 2, 2, 3),
                Padding = new Padding(2, 6, 2, 3) };
            searchFrame.Paint += (sender, args) =>
            {
                using (var pen = new Pen(DashboardTheme.Border))
                    args.Graphics.DrawLine(pen, 0, searchFrame.Height - 1, searchFrame.Width - 1, searchFrame.Height - 1);
            };
            searchFrame.Controls.Add(_search);
            find.Controls.Add(searchFrame, 1, 0);
            var next = new DashboardButton { Name = "recordFindNext", Text = "찾기", AccessibleName = "다음 검색 결과", Quiet = true,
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

            // The reference has a title strip, sender/date strip, message,
            // and a lower content area. Use the real selected record fields.
            var detail = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 1, RowCount = 5,
                Margin = new Padding(0), Padding = new Padding(0), BackColor = DashboardTheme.Inbox };
            detail.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            detail.RowStyles.Add(new RowStyle(SizeType.Absolute, 56));
            detail.RowStyles.Add(new RowStyle(SizeType.Absolute, 42));
            detail.RowStyles.Add(new RowStyle(SizeType.Percent, 48));
            detail.RowStyles.Add(new RowStyle(SizeType.Absolute, 38));
            detail.RowStyles.Add(new RowStyle(SizeType.Percent, 52));
            _title.Name = "recordDetailTitle";
            _title.Dock = DockStyle.Fill;
            _title.Margin = new Padding(0);
            _title.Padding = new Padding(15, 0, 10, 0);
            _title.BackColor = DashboardTheme.Field;
            _title.ForeColor = DashboardTheme.Ink;
            _title.Font = new Font("맑은 고딕", 11F, FontStyle.Bold);
            _title.AutoEllipsis = true;
            _title.TextAlign = ContentAlignment.MiddleLeft;
            detail.Controls.Add(_title, 0, 0);
            _metadata.Name = "recordMetadata";
            var metaRow = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2, RowCount = 1,
                Margin = new Padding(0, 0, 0, 1), Padding = new Padding(15, 0, 12, 0),
                BackColor = DashboardTheme.Inbox };
            metaRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            metaRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            metaRow.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            _metadata.Dock = DockStyle.Fill;
            _metadata.Margin = new Padding(0);
            _metadata.Font = _listSubtitleFont;
            _metadata.ForeColor = DashboardTheme.Muted;
            _metadata.BackColor = DashboardTheme.Inbox;
            _metadata.AutoEllipsis = true;
            _metadata.TextAlign = ContentAlignment.MiddleLeft;
            _metadataTime.Dock = DockStyle.Fill;
            _metadataTime.AutoSize = true;
            _metadataTime.Margin = new Padding(4, 0, 0, 0);
            _metadataTime.Font = _listSubtitleFont;
            _metadataTime.ForeColor = DashboardTheme.Muted;
            _metadataTime.TextAlign = ContentAlignment.MiddleRight;
            metaRow.Controls.Add(_metadata, 0, 0);
            metaRow.Controls.Add(_metadataTime, 1, 0);
            detail.Controls.Add(metaRow, 0, 1);
            ConfigureTextPanel(_details, "recordDetailText", "선택한 기록의 전체 정보");
            detail.Controls.Add(_details, 0, 2);
            var section = new Label { Text = _headings[_bodyField], Dock = DockStyle.Fill, Margin = new Padding(0, 1, 0, 0),
                Padding = new Padding(15, 0, 10, 0), BackColor = DashboardTheme.Field,
                ForeColor = DashboardTheme.Ink, Font = _detailLabelFont, TextAlign = ContentAlignment.MiddleLeft };
            detail.Controls.Add(section, 0, 3);
            ConfigureTextPanel(_body, "recordBodyText", _headings[_bodyField]);
            detail.Controls.Add(_body, 0, 4);
            _detailPane = detail;
            Controls.Add(detail, 1, 0);
            grid.RowsAdded += (sender, args) => UpdateCount();
            grid.RowsRemoved += (sender, args) => { UpdateCount(); RefreshDetail(); };
            SetFullTable(false);
            RefreshDetail();
        }

        private void ConfigureTextPanel(RichTextBox box, string name, string accessibleName)
        {
            box.Name = name;
            box.AccessibleName = accessibleName;
            box.Dock = DockStyle.Fill;
            box.Margin = new Padding(12, 8, 12, 8);
            box.BorderStyle = BorderStyle.None;
            box.ReadOnly = true;
            box.DetectUrls = false;
            box.BackColor = DashboardTheme.Surface;
            box.ForeColor = DashboardTheme.Ink;
            box.Font = _detailValueFont;
            box.ScrollBars = RichTextBoxScrollBars.Vertical;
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
                    _grid.Columns[1].Width = 66;
                    _grid.Columns[1].DefaultCellStyle.Alignment = DataGridViewContentAlignment.MiddleRight;
                }
                _grid.ColumnHeadersVisible = value;
                _grid.RowTemplate.Height = value ? 30 : 51;
                _grid.DefaultCellStyle.BackColor = value ? DashboardTheme.Surface : DashboardTheme.Inbox;
                _grid.AlternatingRowsDefaultCellStyle.BackColor = value ? DashboardTheme.Field : DashboardTheme.Inbox;
                _grid.DefaultCellStyle.SelectionBackColor = value ? DashboardTheme.Tint : DashboardTheme.ListSelection;
                foreach (DataGridViewRow row in _grid.Rows) row.Height = _grid.RowTemplate.Height;
                ColumnStyles[0].Width = value ? 100 : 34;
                ColumnStyles[1].Width = value ? 0 : 66;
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

        private static string ShortTime(string value)
        {
            DateTime time;
            return DateTime.TryParse(value, out time) ? (time.Date == DateTime.Today ?
                time.ToString("HH:mm") : time.ToString("MM/dd")) : value;
        }

        private void PaintListCell(object sender, DataGridViewCellPaintingEventArgs args)
        {
            if (_fullTable || args.RowIndex < 0 || args.ColumnIndex > 1) return;
            var row = _grid.Rows[args.RowIndex];
            var bounds = args.CellBounds;
            bool selected = row.Selected;
            var bg = selected ? DashboardTheme.ListSelection : DashboardTheme.Inbox;
            using (var brush = new SolidBrush(bg)) args.Graphics.FillRectangle(brush, bounds);
            var flags = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine |
                TextFormatFlags.EndEllipsis | TextFormatFlags.NoPrefix;
            Color ink = selected ? DashboardTheme.SidebarActive : DashboardTheme.Ink;
            Color muted = selected ? DashboardTheme.SidebarActive : DashboardTheme.Muted;
            if (args.ColumnIndex == 0)
            {
                TextRenderer.DrawText(args.Graphics, Convert.ToString(row.Cells[_primary].Value), _listTitleFont,
                    new Rectangle(bounds.X + 10, bounds.Y + 5, Math.Max(1, bounds.Width - 16), 21),
                    ink, flags | TextFormatFlags.Left);
                TextRenderer.DrawText(args.Graphics, Convert.ToString(row.Cells[_secondary].Value), _listSubtitleFont,
                    new Rectangle(bounds.X + 10, bounds.Y + 26, Math.Max(1, bounds.Width - 16), 18),
                    muted, flags | TextFormatFlags.Left);
            }
            else
            {
                TextRenderer.DrawText(args.Graphics, ShortTime(Convert.ToString(row.Cells[_timestamp].Value)), _listSubtitleFont,
                    new Rectangle(bounds.X, bounds.Y + 5, Math.Max(1, bounds.Width - 8), 21),
                    muted, flags | TextFormatFlags.Right);
                string status = Convert.ToString(row.Cells[_status].Value);
                Color statusInk = selected ? ink : status == "오류" ? DashboardTheme.Red :
                    status == "경고" ? DashboardTheme.Amber : muted;
                TextRenderer.DrawText(args.Graphics, status, _listSubtitleFont,
                    new Rectangle(bounds.X, bounds.Y + 26, Math.Max(1, bounds.Width - 8), 18),
                    statusInk, flags | TextFormatFlags.Right);
            }
            using (var pen = new Pen(DashboardTheme.Divider))
                args.Graphics.DrawLine(pen, bounds.Left, bounds.Bottom - 1, bounds.Right, bounds.Bottom - 1);
            if (selected && _grid.Focused && _grid.CurrentCellAddress == new Point(args.ColumnIndex, args.RowIndex))
                ControlPaint.DrawFocusRectangle(args.Graphics, Rectangle.Inflate(bounds, -2, -2), ink, bg);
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
                _metadata.Text = "";
                _metadataTime.Text = "";
                _body.Clear();
                _details.Text = "목록에서 항목을 선택하면 세부 내용이 표시됩니다.";
                return;
            }
            var values = row.Cells.Cast<DataGridViewCell>().Select(cell => Convert.ToString(cell.Value)).ToArray();
            if (_previousValues != null && _previousValues.SequenceEqual(values)) return;
            _previousValues = values;
            _title.Text = string.IsNullOrWhiteSpace(values[_primary]) ? "상세 정보" : values[_primary];
            _metadata.Text = values[_status];
            _metadata.ForeColor = values[_status] == "오류" ? DashboardTheme.Red :
                values[_status] == "경고" ? DashboardTheme.Amber : DashboardTheme.Muted;
            _metadataTime.Text = values[_timestamp];
            _body.Text = string.IsNullOrEmpty(values[_bodyField]) ? "—" : values[_bodyField];
            _body.Select(0, 0);
            _details.SuspendLayout();
            try
            {
                _details.Clear();
                // Compact key/value metadata. Long message and environment
                // fields retain their own full-width paragraph and wrapping.
                for (int i = 0; i < _headings.Length; i++)
                {
                    if (i == _bodyField) continue;
                    bool block = _headings[i] == "환경";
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
