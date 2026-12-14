using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Windows.Forms;

namespace WebJku
{
    internal sealed partial class MainForm
    {
        internal static string WorkProfileHelpText()
        {
            return "작업 모드 안내\n\n" +
                "속도 우선\n" +
                "대량의 독립적인 읽기·검색을 한 번에 처리해 GPT와 MCP 사이의 왕복 호출 수를 줄입니다. " +
                "큰 프로젝트 탐색이나 반복 조회가 많은 작업에 유리합니다.\n" +
                "일괄 처리: 최대 64개 · 동시 8개 · 기본 60,000자 · 최대 80,000자\n\n" +
                "균형 · 권장\n" +
                "대부분의 로컬 개발 작업에 권장하는 기본 모드입니다. 호출 수를 충분히 줄이면서 한 번의 응답이 지나치게 커지지 않도록 조정했습니다.\n" +
                "일괄 처리: 최대 32개 · 동시 4개 · 기본 48,000자 · 최대 64,000자\n\n" +
                "안정성 우선\n" +
                "작은 묶음으로 처리해 한 번의 결과 크기와 로컬 자원 사용 폭을 줄입니다. " +
                "대형 파일이나 변동이 많은 작업을 보수적으로 다룰 때 적합합니다.\n" +
                "일괄 처리: 최대 10개 · 동시 1개 · 기본 20,000자 · 최대 30,000자\n\n" +
                "공통 안전장치\n" +
                "원자적 저장, 안전한 되돌리기, AGENTS.md 지침 확인, 패치 사전 검증은 모든 모드에서 동일하게 유지됩니다.";
        }

        internal static string OAuthRefreshHelpText()
        {
            return "OAuth 암호 갱신\n\n" +
                "1. 새 암호 생성·저장\n" +
                "갱신하면 새 소유자 암호를 만들어 설정 파일에 즉시 저장합니다. 실행 중인 서버에는 아직 기존 암호가 적용되어 있습니다.\n\n" +
                "2. 서버 재시작\n" +
                "상단의 재시작 버튼으로 서버를 다시 시작하면 새 암호가 OAuth 연결 승인 페이지에 적용됩니다.\n\n" +
                "3. 다음 연결 승인\n" +
                "새 ChatGPT/MCP 클라이언트를 연결하거나 다시 승인할 때 표시·복사한 새 암호를 웹쫀쿠 연결 승인 페이지에 입력합니다.\n\n" +
                "기존 연결\n" +
                "이미 발급된 OAuth 접속 토큰은 유지되므로 정상적으로 연결되어 있는 클라이언트는 보통 다시 연결할 필요가 없습니다.";
        }

        private void ConfigureOAuthRefreshToolTip(Control button)
        {
            var text = OAuthRefreshHelpText();
            _oauthRefreshToolTip.OwnerDraw = true;
            _oauthRefreshToolTip.InitialDelay = 450;
            _oauthRefreshToolTip.ReshowDelay = 100;
            _oauthRefreshToolTip.AutoPopDelay = 14000;
            _oauthRefreshToolTip.ShowAlways = true;
            _oauthRefreshToolTip.UseAnimation = false;
            _oauthRefreshToolTip.UseFading = false;
            _oauthRefreshToolTip.Popup += (sender, args) =>
                args.ToolTipSize = new Size(540, MeasureOAuthRefreshToolTipHeight(540));
            _oauthRefreshToolTip.Draw += (sender, args) =>
            {
                using (var background = new SolidBrush(DashboardTheme.Surface))
                    args.Graphics.FillRectangle(background, args.Bounds);
                using (var pen = new Pen(BorderColor))
                    args.Graphics.DrawRectangle(pen, 0, 0, Math.Max(0, args.Bounds.Width - 1), Math.Max(0, args.Bounds.Height - 1));
                DrawOAuthRefreshToolTip(args.Graphics, args.Bounds);
            };
            _oauthRefreshToolTip.SetToolTip(button, text);
        }

        private static void DrawOAuthRefreshToolTip(Graphics graphics, Rectangle bounds)
        {
            const TextFormatFlags flags = TextFormatFlags.Left | TextFormatFlags.Top |
                TextFormatFlags.NoPrefix | TextFormatFlags.WordBreak;
            using (var titleFont = new Font("맑은 고딕", 10.5F, FontStyle.Bold))
            using (var headingFont = new Font("맑은 고딕", 9.5F, FontStyle.Bold))
            using (var bodyFont = new Font("맑은 고딕", 9.5F, FontStyle.Regular))
            using (var separator = new Pen(BorderColor))
            {
                var content = new Rectangle(bounds.Left + 14, bounds.Top + 12, bounds.Width - 28, bounds.Height - 24);
                TextRenderer.DrawText(graphics, "OAuth 암호 갱신", titleFont,
                    new Rectangle(content.Left + 2, content.Top, content.Width, 24), DashboardTheme.AccentInk,
                    TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                graphics.DrawLine(separator, content.Left, content.Top + 29, content.Right, content.Top + 29);

                var y = content.Top + 38;
                DrawOAuthRefreshStep(graphics, content.Left, ref y, content.Width,
                    "1", "새 암호 생성·저장",
                    "새 소유자 암호를 만들고 설정 파일에 즉시 저장합니다. 실행 중인 서버는 아직 기존 암호를 사용합니다.",
                    headingFont, bodyFont, flags);
                DrawOAuthRefreshStep(graphics, content.Left, ref y, content.Width,
                    "2", "서버 재시작",
                    "상단의 재시작 버튼으로 서버를 다시 시작하면 새 암호가 OAuth 연결 승인 페이지에 적용됩니다.",
                    headingFont, bodyFont, flags);
                DrawOAuthRefreshStep(graphics, content.Left, ref y, content.Width,
                    "3", "다음 연결 승인",
                    "새 ChatGPT/MCP 연결 또는 재승인 때 표시·복사한 새 암호를 웹쫀쿠 연결 승인 페이지에 입력합니다.",
                    headingFont, bodyFont, flags);

                var noteText =
                    "이미 발급된 OAuth 접속 토큰은 그대로 유효하므로 정상 연결 중인 클라이언트는 보통 다시 연결할 필요가 없습니다.";
                var noteTextHeight = MeasureWrappedTextHeight(noteText, bodyFont, content.Width - 20);
                var noteHeight = 31 + noteTextHeight + 9;
                var note = new Rectangle(content.Left, y + 4, content.Width, noteHeight);
                using (var background = new SolidBrush(DashboardTheme.Tint))
                using (var border = new Pen(DashboardTheme.Border))
                {
                    graphics.FillRectangle(background, note);
                    graphics.DrawRectangle(border, note.Left, note.Top, note.Width - 1, note.Height - 1);
                }
                TextRenderer.DrawText(graphics, "기존 연결은 유지됩니다", headingFont,
                    new Rectangle(note.Left + 10, note.Top + 6, note.Width - 20, 20), DashboardTheme.AccentInk,
                    TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                TextRenderer.DrawText(graphics, noteText, bodyFont,
                    new Rectangle(note.Left + 10, note.Top + 29, note.Width - 20, noteTextHeight),
                    TextColor, flags);
            }
        }

        internal static int MeasureOAuthRefreshToolTipHeight(int width)
        {
            using (var bodyFont = new Font("맑은 고딕", 9.5F, FontStyle.Regular))
            {
                var contentWidth = Math.Max(120, width - 28);
                var descriptionWidth = Math.Max(80, contentWidth - 49);
                var height = 12 + 38;
                height += MeasureOAuthRefreshStepHeight(
                    "새 소유자 암호를 만들고 설정 파일에 즉시 저장합니다. 실행 중인 서버는 아직 기존 암호를 사용합니다.",
                    bodyFont, descriptionWidth) + 7;
                height += MeasureOAuthRefreshStepHeight(
                    "상단의 재시작 버튼으로 서버를 다시 시작하면 새 암호가 OAuth 연결 승인 페이지에 적용됩니다.",
                    bodyFont, descriptionWidth) + 7;
                height += MeasureOAuthRefreshStepHeight(
                    "새 ChatGPT/MCP 연결 또는 재승인 때 표시·복사한 새 암호를 웹쫀쿠 연결 승인 페이지에 입력합니다.",
                    bodyFont, descriptionWidth) + 7;

                var noteText =
                    "이미 발급된 OAuth 접속 토큰은 그대로 유효하므로 정상 연결 중인 클라이언트는 보통 다시 연결할 필요가 없습니다.";
                var noteTextHeight = MeasureWrappedTextHeight(noteText, bodyFont, contentWidth - 20);
                height += 4 + 31 + noteTextHeight + 9;
                return height + 12;
            }
        }

        private static int MeasureOAuthRefreshStepHeight(string description, Font bodyFont, int width)
        {
            return 31 + MeasureWrappedTextHeight(description, bodyFont, width) + 8;
        }

        private static int MeasureWrappedTextHeight(string text, Font font, int width)
        {
            const TextFormatFlags flags = TextFormatFlags.Left | TextFormatFlags.Top |
                TextFormatFlags.NoPrefix | TextFormatFlags.WordBreak;
            var measured = TextRenderer.MeasureText(text, font,
                new Size(Math.Max(1, width), 2000), flags);
            return Math.Max(font.Height, measured.Height) + 2;
        }

        private static void DrawOAuthRefreshStep(Graphics graphics, int left, ref int y, int width,
            string number, string title, string description, Font headingFont, Font bodyFont,
            TextFormatFlags flags)
        {
            var descriptionHeight = MeasureWrappedTextHeight(description, bodyFont, width - 49);
            var height = 31 + descriptionHeight + 8;
            var box = new Rectangle(left, y, width, height);
            using (var background = new SolidBrush(DashboardTheme.Field))
            using (var border = new Pen(BorderColor))
            using (var badge = new SolidBrush(DashboardTheme.Accent))
            {
                graphics.FillRectangle(background, box);
                graphics.DrawRectangle(border, box.Left, box.Top, box.Width - 1, box.Height - 1);
                graphics.FillEllipse(badge, box.Left + 9, box.Top + 8, 22, 22);
            }
            using (var badgeFont = new Font("맑은 고딕", 8.5F, FontStyle.Bold))
                TextRenderer.DrawText(graphics, number, badgeFont,
                    new Rectangle(box.Left + 9, box.Top + 8, 22, 22), DashboardTheme.AccentText,
                    TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            TextRenderer.DrawText(graphics, title, headingFont,
                new Rectangle(box.Left + 39, box.Top + 7, box.Width - 49, 21), TextColor,
                TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            TextRenderer.DrawText(graphics, description, bodyFont,
                new Rectangle(box.Left + 39, box.Top + 29, box.Width - 49, descriptionHeight),
                DashboardTheme.Muted, flags);
            y += height + 7;
        }

        private void ConfigureWorkProfileToolTip(Control frame)
        {
            var text = WorkProfileHelpText();
            _workProfileToolTip.OwnerDraw = true;
            _workProfileToolTip.InitialDelay = 450;
            _workProfileToolTip.ReshowDelay = 100;
            _workProfileToolTip.AutoPopDelay = 12000;
            _workProfileToolTip.ShowAlways = true;
            _workProfileToolTip.UseAnimation = false;
            _workProfileToolTip.UseFading = false;
            _workProfileToolTip.Popup += (sender, args) =>
            {
                args.ToolTipSize = new Size(560, 414);
            };
            _workProfileToolTip.Draw += (sender, args) =>
            {
                using (var background = new SolidBrush(DashboardTheme.Surface))
                    args.Graphics.FillRectangle(background, args.Bounds);
                using (var pen = new Pen(BorderColor))
                    args.Graphics.DrawRectangle(pen, 0, 0, Math.Max(0, args.Bounds.Width - 1), Math.Max(0, args.Bounds.Height - 1));
                DrawWorkProfileToolTip(args.Graphics, args.Bounds);
            };
            _workProfileToolTip.SetToolTip(_workProfile, text);
            _workProfileToolTip.SetToolTip(frame, text);
        }

        private static void DrawWorkProfileToolTip(Graphics graphics, Rectangle bounds)
        {
            const TextFormatFlags flags = TextFormatFlags.Left | TextFormatFlags.Top |
                TextFormatFlags.NoPrefix | TextFormatFlags.WordBreak;
            using (var titleFont = new Font("맑은 고딕", 10.5F, FontStyle.Bold))
            using (var headingFont = new Font("맑은 고딕", 9.5F, FontStyle.Bold))
            using (var bodyFont = new Font("맑은 고딕", 9.5F, FontStyle.Regular))
            using (var separator = new Pen(BorderColor))
            {
                var content = new Rectangle(bounds.Left + 14, bounds.Top + 12, bounds.Width - 28, bounds.Height - 24);
                TextRenderer.DrawText(graphics, "작업 모드 안내", titleFont,
                    new Rectangle(content.Left + 2, content.Top, content.Width, 24), DashboardTheme.AccentInk,
                    TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                graphics.DrawLine(separator, content.Left, content.Top + 29, content.Right, content.Top + 29);

                var y = content.Top + 38;
                DrawWorkProfileSection(graphics, content.Left, ref y, content.Width,
                    "속도 우선",
                    "대량의 독립적인 읽기·검색을 한 번에 처리해 GPT↔MCP 왕복 횟수를 줄입니다. 큰 프로젝트 탐색이나 반복 조회가 많은 작업에 유리합니다.",
                    "최대 64개  ·  동시 8개  ·  기본 60,000자  ·  최대 80,000자",
                    false, headingFont, bodyFont, flags);
                DrawWorkProfileSection(graphics, content.Left, ref y, content.Width,
                    "균형",
                    "대부분의 로컬 개발 작업에 권장합니다. 호출 수를 충분히 줄이면서 한 번의 결과가 지나치게 커지지 않도록 조정한 기본 모드입니다.",
                    "최대 32개  ·  동시 4개  ·  기본 48,000자  ·  최대 64,000자",
                    true, headingFont, bodyFont, flags);
                DrawWorkProfileSection(graphics, content.Left, ref y, content.Width,
                    "안정성 우선",
                    "작은 묶음으로 처리해 결과 크기와 로컬 자원 사용 폭을 줄입니다. 대형 파일이나 변동이 많은 작업을 보수적으로 다룰 때 적합합니다.",
                    "최대 10개  ·  동시 1개  ·  기본 20,000자  ·  최대 30,000자",
                    false, headingFont, bodyFont, flags);

                var safeTop = y + 3;
                TextRenderer.DrawText(graphics, "공통 안전장치", headingFont,
                    new Rectangle(content.Left + 2, safeTop, content.Width - 4, 22), TextColor,
                    TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                TextRenderer.DrawText(graphics,
                    "원자적 저장 · 안전한 되돌리기 · AGENTS.md 지침 확인 · 패치 사전 검증은 모든 모드에서 동일하게 유지됩니다.",
                    bodyFont, new Rectangle(content.Left + 2, safeTop + 24, content.Width - 4, 42),
                    DashboardTheme.Muted, flags);
            }
        }

        private static void DrawWorkProfileSection(Graphics graphics, int left, ref int y, int width,
            string title, string description, string limits, bool recommended,
            Font headingFont, Font bodyFont, TextFormatFlags flags)
        {
            const int height = 86;
            var box = new Rectangle(left, y, width, height);
            using (var background = new SolidBrush(recommended
                ? DashboardTheme.Tint
                : DashboardTheme.Field))
            using (var pen = new Pen(recommended ? DashboardTheme.Border : BorderColor))
            {
                graphics.FillRectangle(background, box);
                graphics.DrawRectangle(pen, box.Left, box.Top, box.Width - 1, box.Height - 1);
            }

            TextRenderer.DrawText(graphics, title, headingFont,
                new Rectangle(box.Left + 10, box.Top + 7, 120, 21),
                recommended ? DashboardTheme.AccentInk : TextColor,
                TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            if (recommended)
            {
                var badge = new Rectangle(box.Left + 71, box.Top + 7, 42, 20);
                using (var badgeBrush = new SolidBrush(DashboardTheme.Accent)) graphics.FillRectangle(badgeBrush, badge);
                using (var badgeFont = new Font("맑은 고딕", 8F, FontStyle.Bold))
                    TextRenderer.DrawText(graphics, "권장", badgeFont, badge, DashboardTheme.AccentText,
                        TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            }
            TextRenderer.DrawText(graphics, description, bodyFont,
                new Rectangle(box.Left + 10, box.Top + 31, box.Width - 20, 35), TextColor, flags);
            TextRenderer.DrawText(graphics, limits, bodyFont,
                new Rectangle(box.Left + 10, box.Bottom - 22, box.Width - 20, 18),
                DashboardTheme.Muted,
                TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            y += height + 7;
        }
    }
}
