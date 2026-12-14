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
            args.DrawBackground();
            var bounds = new Rectangle(args.Bounds.X + 4, args.Bounds.Y, Math.Max(0, args.Bounds.Width - 8), args.Bounds.Height);
            TextRenderer.DrawText(args.Graphics, combo.Items[args.Index].ToString(), combo.Font, bounds,
                args.ForeColor, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            args.DrawFocusRectangle();
        }

        private static Control FlatInputFor(TextBox input)
        {
            input.Dock = DockStyle.Fill;
            input.Margin = new Padding(0);
            var frame = new FlatInputPanel(BorderColor)
            {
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
            var frame = new FlatInputPanel(BorderColor, new Padding(1))
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(0)
            };
            frame.Controls.Add(content);
            return frame;
        }

        private static Button ButtonFor(string text, EventHandler action)
        {
            var width = ButtonWidthFor(text);
            var button = new Button
            {
                Text = text,
                AutoSize = false,
                Size = new Size(width, 32),
                MinimumSize = new Size(width, 32),
                Padding = new Padding(6, 1, 6, 2),
                Margin = new Padding(3, 2, 3, 2),
                Anchor = AnchorStyles.None,
                FlatStyle = FlatStyle.Flat,
                BackColor = WorkAreaColor,
                ForeColor = TextColor,
                Font = new Font("맑은 고딕", 9.5F, FontStyle.Regular),
                Cursor = Cursors.Hand,
                UseVisualStyleBackColor = false
            };
            button.FlatAppearance.BorderColor = BorderColor;
            button.FlatAppearance.BorderSize = 1;
            button.FlatAppearance.MouseOverBackColor = Color.FromArgb(239, 247, 252);
            button.FlatAppearance.MouseDownBackColor = Color.FromArgb(224, 240, 250);
            button.Click += action;
            return button;
        }

        internal static int ButtonWidthFor(string text)
        {
            using (var font = new Font("맑은 고딕", 9.5F, FontStyle.Regular))
                return Math.Max(85, TextRenderer.MeasureText(text ?? "", font).Width + 28);
        }

        private static DataGridView CreateGrid(string[] headings, int[] widths)
        {
            var grid = new DataGridView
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
                BackgroundColor = SystemColors.Window,
                BorderStyle = BorderStyle.None,
                GridColor = Color.FromArgb(225, 230, 235),
                EnableHeadersVisualStyles = false,
                ColumnHeadersBorderStyle = DataGridViewHeaderBorderStyle.None,
                CellBorderStyle = DataGridViewCellBorderStyle.SingleHorizontal,
                ColumnHeadersHeight = 32,
                ColumnHeadersHeightSizeMode = DataGridViewColumnHeadersHeightSizeMode.DisableResizing,
                RowTemplate = { Height = 29 }
            };
            grid.ColumnHeadersDefaultCellStyle.BackColor = HeaderColor;
            grid.ColumnHeadersDefaultCellStyle.ForeColor = TextColor;
            grid.ColumnHeadersDefaultCellStyle.Font = new Font("맑은 고딕", 9.5F, FontStyle.Regular);
            grid.ColumnHeadersDefaultCellStyle.SelectionBackColor = HeaderColor;
            grid.ColumnHeadersDefaultCellStyle.Alignment = DataGridViewContentAlignment.MiddleLeft;
            grid.ColumnHeadersDefaultCellStyle.Padding = new Padding(5, 0, 5, 0);
            grid.ColumnHeadersDefaultCellStyle.WrapMode = DataGridViewTriState.False;
            grid.DefaultCellStyle.BackColor = Color.White;
            grid.DefaultCellStyle.ForeColor = TextColor;
            grid.DefaultCellStyle.SelectionBackColor = Color.FromArgb(218, 237, 249);
            grid.DefaultCellStyle.SelectionForeColor = TextColor;
            grid.DefaultCellStyle.Padding = new Padding(3, 0, 3, 0);
            grid.CellPainting += PaintGridHeader;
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
            using (var pen = new Pen(BorderColor))
            {
                var right = args.CellBounds.Right - 1;
                var bottom = args.CellBounds.Bottom - 1;
                args.Graphics.DrawLine(pen, args.CellBounds.Left, bottom, right, bottom);
                var grid = sender as DataGridView;
                if (grid != null && args.ColumnIndex < grid.ColumnCount - 1)
                    args.Graphics.DrawLine(pen, right, args.CellBounds.Top, right, bottom);
            }
            args.Handled = true;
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
            grid.SuspendLayout();
            try
            {
                if (!stable)
                {
                    grid.Rows.Clear();
                    foreach (var row in desired)
                    {
                        var index = grid.Rows.Add(row.Value);
                        grid.Rows[index].Tag = row.Key;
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
