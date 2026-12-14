using System;
using System.Collections.Generic;
using System.Drawing;
using System.Globalization;
using System.Linq;
using System.Windows.Forms;

namespace WebJku
{
    internal sealed partial class MainForm
    {
        private static Label LabelFor(string text)
        {
            return new Label { Text = text, AutoSize = true, Anchor = AnchorStyles.Left, ForeColor = TextColor };
        }

        private static void DrawWorkProfileItem(object sender, DrawItemEventArgs args)
        {
            var combo = sender as ComboBox;
            if (combo == null || args.Index < 0 || args.Index >= combo.Items.Count) return;
            bool selected = (args.State & DrawItemState.Selected) != 0;
            using (var brush = new SolidBrush(selected ? DashboardTheme.GridSelection : DashboardTheme.Field))
                args.Graphics.FillRectangle(brush, args.Bounds);
            var bounds = new Rectangle(args.Bounds.X + 4, args.Bounds.Y, Math.Max(0, args.Bounds.Width - 8), args.Bounds.Height);
            TextRenderer.DrawText(args.Graphics, combo.Items[args.Index].ToString(), combo.Font, bounds,
                DashboardTheme.Ink, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            args.DrawFocusRectangle();
        }

        private static Control FlatInputFor(TextBox input)
        {
            input.ForeColor = TextColor;
            input.Dock = DockStyle.Fill;
            input.Margin = new Padding(0);
            var frame = new FlatInputPanel(BorderColor) { BackColor = DashboardTheme.Field,
                Height = 32,
                Anchor = AnchorStyles.Left | AnchorStyles.Right
            };
            frame.Controls.Add(input);
            return frame;
        }

        private static Control FlatBoxFor(Control content)
        {
            content.Dock = DockStyle.Fill;
            content.Margin = new Padding(0);
            var frame = new FlatInputPanel(Color.Empty, new Padding(0)) {
                BackColor = DashboardTheme.Surface, CornerRadius = 4,
                Dock = DockStyle.Fill,
                Margin = new Padding(0)
            };
            frame.Controls.Add(content);
            return frame;
        }

        private static Button ButtonFor(string text, EventHandler action, bool primary = false)
        {
            var width = ButtonWidthFor(text);
            var button = new DashboardButton
            {
                Primary = primary,
                Text = text,
                AutoSize = false,
                Size = new Size(width, 32),
                MinimumSize = new Size(width, 32),
                Padding = new Padding(6, 1, 6, 2),
                Margin = new Padding(3, 2, 3, 2),
                Anchor = AnchorStyles.None,
                FlatStyle = FlatStyle.Flat,
                BackColor = DashboardTheme.Surface,
                ForeColor = TextColor,
                Font = new Font("Segoe UI", 9.5F, FontStyle.Regular),
                Cursor = Cursors.Hand,
                UseVisualStyleBackColor = false
            };
            button.FlatAppearance.BorderSize = 0;
            button.Click += action;
            return button;
        }

        internal static int ButtonWidthFor(string text)
        {
            using (var font = new Font("Segoe UI", 9.5F, FontStyle.Regular))
                return Math.Max(85, TextRenderer.MeasureText(text ?? "", font).Width + 28);
        }

        private static DataGridView CreateGrid(string[] headings, int[] widths)
        {
            var grid = new FluentDataGridView
            {
                Dock = DockStyle.Fill,
                ReadOnly = true,
                AllowUserToAddRows = false,
                AllowUserToDeleteRows = false,
                AllowUserToOrderColumns = false,
                RowHeadersVisible = false,
                SelectionMode = DataGridViewSelectionMode.FullRowSelect,
                MultiSelect = false,
                AutoSizeRowsMode = DataGridViewAutoSizeRowsMode.None,
                AutoGenerateColumns = false,
                BackgroundColor = DashboardTheme.GridSurface,
                BorderStyle = BorderStyle.None,
                GridColor = DashboardTheme.Divider,
                EnableHeadersVisualStyles = false,
                ColumnHeadersBorderStyle = DataGridViewHeaderBorderStyle.None,
                CellBorderStyle = DataGridViewCellBorderStyle.SingleHorizontal,
                ColumnHeadersHeight = 31,
                ColumnHeadersHeightSizeMode = DataGridViewColumnHeadersHeightSizeMode.DisableResizing,
                RowTemplate = { Height = 30 }
            };
            grid.ColumnHeadersDefaultCellStyle.BackColor = HeaderColor;
            grid.ColumnHeadersDefaultCellStyle.ForeColor = Color.FromArgb(212, 223, 231);
            grid.ColumnHeadersDefaultCellStyle.Font = new Font("Segoe UI Semibold", 9F, FontStyle.Regular);
            grid.ColumnHeadersDefaultCellStyle.SelectionBackColor = HeaderColor;
            grid.ColumnHeadersDefaultCellStyle.SelectionForeColor = TextColor;
            grid.ColumnHeadersDefaultCellStyle.Alignment = DataGridViewContentAlignment.MiddleLeft;
            grid.ColumnHeadersDefaultCellStyle.Padding = new Padding(9, 0, 5, 0);
            grid.ColumnHeadersDefaultCellStyle.WrapMode = DataGridViewTriState.False;
            grid.DefaultCellStyle.BackColor = DashboardTheme.GridSurface;
            grid.DefaultCellStyle.ForeColor = TextColor;
            grid.DefaultCellStyle.SelectionBackColor = DashboardTheme.GridSelection;
            grid.AlternatingRowsDefaultCellStyle.BackColor = DashboardTheme.GridAlternate;
            grid.DefaultCellStyle.SelectionForeColor = DashboardTheme.Ink;
            grid.DefaultCellStyle.Padding = new Padding(9, 0, 6, 0);
            grid.CellPainting += PaintGridHeader;
            grid.CellFormatting += FormatGridStatus;
            for (var index = 0; index < headings.Length; index++)
                grid.Columns.Add(new DataGridViewTextBoxColumn { HeaderText = headings[index], Width = widths[index], SortMode = DataGridViewColumnSortMode.NotSortable });
            return grid;
        }

        private static DataGridView CreatePathRuleGrid()
        {
            var grid = CreateGrid(new[] { "디렉터리", "읽기", "쓰기" }, new[] { 650, 90, 90 });
            grid.ReadOnly = false;
            grid.Columns.Clear();
            grid.Columns.Add(new DataGridViewTextBoxColumn
            {
                HeaderText = "디렉터리", AutoSizeMode = DataGridViewAutoSizeColumnMode.Fill,
                ReadOnly = true, SortMode = DataGridViewColumnSortMode.NotSortable
            });
            grid.Columns.Add(new DataGridViewCheckBoxColumn
            {
                HeaderText = "읽기", Width = 90, ReadOnly = false,
                SortMode = DataGridViewColumnSortMode.NotSortable,
                FlatStyle = FlatStyle.Standard
            });
            grid.Columns.Add(new DataGridViewCheckBoxColumn
            {
                HeaderText = "쓰기", Width = 90, ReadOnly = false,
                SortMode = DataGridViewColumnSortMode.NotSortable,
                FlatStyle = FlatStyle.Standard
            });
            grid.CellPainting += (sender, args) =>
            {
                if (args.RowIndex < 0 || args.ColumnIndex < 1 || SystemInformation.HighContrast) return;
                args.PaintBackground(args.CellBounds, true);
                bool isChecked = args.FormattedValue is bool && (bool)args.FormattedValue;
                const int size = 17;
                var box = new Rectangle(args.CellBounds.Left + (args.CellBounds.Width - size) / 2,
                    args.CellBounds.Top + (args.CellBounds.Height - size) / 2, size, size);
                DashboardTheme.PaintRounded(args.Graphics, box, 3, isChecked ? DashboardTheme.Accent : DashboardTheme.Field,
                    isChecked ? DashboardTheme.Accent : DashboardTheme.Border);
                if (isChecked)
                    using (var pen = new Pen(DashboardTheme.AccentText, 1.7f))
                        args.Graphics.DrawLines(pen, new[] { new Point(box.Left + 3, box.Top + 8), new Point(box.Left + 7, box.Bottom - 4), new Point(box.Right - 3, box.Top + 4) });
                args.Paint(args.ClipBounds, DataGridViewPaintParts.Border | DataGridViewPaintParts.Focus);
                args.Handled = true;
            };
            grid.CurrentCellDirtyStateChanged += (sender, args) =>
            {
                if (grid.IsCurrentCellDirty) grid.CommitEdit(DataGridViewDataErrorContexts.Commit);
            };
            return grid;
        }

        private static void PaintGridHeader(object sender, DataGridViewCellPaintingEventArgs args)
        {
            if (args.RowIndex != -1 || args.ColumnIndex < 0) return;
            args.PaintBackground(args.CellBounds, false);
            args.PaintContent(args.CellBounds);
            using (var pen = new Pen(Color.FromArgb(71, 81, 91)))
            {
                var right = args.CellBounds.Right - 1;
                var bottom = args.CellBounds.Bottom - 1;
                args.Graphics.DrawLine(pen, args.CellBounds.Left, bottom, right, bottom);
                if (args.ColumnIndex < ((DataGridView)sender).Columns.Count - 1)
                    args.Graphics.DrawLine(pen, right, args.CellBounds.Top, right, bottom);
            }
            args.Handled = true;
        }

        private static void FormatGridStatus(object sender, DataGridViewCellFormattingEventArgs args)
        {
            var grid = (DataGridView)sender;
            if (args.ColumnIndex < 0 || args.RowIndex < 0) return;
            var heading = grid.Columns[args.ColumnIndex].HeaderText;
            if (heading != "상태" && heading != "수준" && heading != "활성") return;
            var value = Convert.ToString(args.Value);
            var color = value == "오류" ? DashboardTheme.Red :
                value == "경고" ? DashboardTheme.Amber :
                value == "작업 중" || value == "최근 활동" || value == "예" ? DashboardTheme.Green :
                value == "대기" || value == "아니오" ? DashboardTheme.Muted : TextColor;
            args.CellStyle.ForeColor = color;
            args.CellStyle.SelectionForeColor = color;
        }

        // Preserve actual stable identities without changing columns or ordering.
        internal static void ReplaceStableRows(DataGridView grid, IEnumerable<KeyValuePair<string, object[]>> rows)
        {
            if (grid.IsDisposed || grid.Disposing) return;
            var desired = rows.ToArray();
            int oldCount = grid.Rows.Count, common = Math.Min(oldCount, desired.Length);
            var oldKeys = new HashSet<string>(StringComparer.Ordinal);
            var newKeys = new HashSet<string>(StringComparer.Ordinal);
            bool stable = grid.DataSource == null && grid.SortedColumn == null &&
                !grid.AllowUserToAddRows && !grid.IsCurrentCellInEditMode && !grid.IsCurrentCellDirty;
            for (int i = 0; stable && i < oldCount; i++)
            {
                var key = grid.Rows[i].Tag as string;
                stable = !string.IsNullOrEmpty(key) && oldKeys.Add(key);
            }
            for (int i = 0; stable && i < desired.Length; i++)
            {
                var row = desired[i];
                stable = !string.IsNullOrEmpty(row.Key) && newKeys.Add(row.Key) &&
                    row.Value != null && row.Value.Length == grid.ColumnCount &&
                    (i >= common || string.Equals(grid.Rows[i].Tag as string, row.Key, StringComparison.Ordinal));
            }
            string selectedKey = grid.CurrentRow != null && grid.CurrentRow.Selected ? grid.CurrentRow.Tag as string : null;
            int selectedColumn = grid.CurrentCell == null ? 0 : grid.CurrentCell.ColumnIndex;
            grid.SuspendLayout();
            try
            {
                if (!stable)
                {
                    grid.Rows.Clear();
                    DataGridViewRow selected = null;
                    foreach (var row in desired)
                    {
                        var index = grid.Rows.Add(row.Value);
                        grid.Rows[index].Tag = row.Key;
                        if (selectedKey != null && row.Key == selectedKey) selected = grid.Rows[index];
                    }
                    if (selected != null)
                    {
                        int column = selectedColumn < grid.ColumnCount && grid.Columns[selectedColumn].Visible
                            ? selectedColumn : grid.Columns.Cast<DataGridViewColumn>().First(c => c.Visible).Index;
                        grid.ClearSelection();
                        grid.CurrentCell = selected.Cells[column];
                        selected.Selected = true;
                    }
                    return;
                }
                for (var i = 0; i < common; i++)
                    for (var j = 0; j < desired[i].Value.Length; j++)
                        if (!object.Equals(grid.Rows[i].Cells[j].Value, desired[i].Value[j]))
                            grid.Rows[i].Cells[j].Value = desired[i].Value[j];
                for (var i = oldCount - 1; i >= desired.Length; i--) grid.Rows.RemoveAt(i);
                for (var i = oldCount; i < desired.Length; i++)
                {
                    var index = grid.Rows.Add(desired[i].Value);
                    grid.Rows[index].Tag = desired[i].Key;
                }
            }
            finally { grid.ResumeLayout(); }
        }

        private static void ReplaceRows(DataGridView grid, IEnumerable<object[]> rows)
        {
            grid.SuspendLayout();
            try
            {
                grid.Rows.Clear();
                foreach (var row in rows) grid.Rows.Add(row);
            }
            finally { grid.ResumeLayout(); }
        }

        private static long UnixNow() { return (long)(DateTime.UtcNow - new DateTime(1970, 1, 1)).TotalSeconds; }

        private static string FormatTime(long value)
        {
            if (value <= 0) return "-";
            return new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc).AddSeconds(value).ToLocalTime().ToString("yyyy-MM-dd HH:mm:ss");
        }

        private static string Tail(string value, int count)
        {
            if (string.IsNullOrEmpty(value)) return "-";
            return "…" + (value.Length <= count ? value : value.Substring(value.Length - count));
        }
    }
}
