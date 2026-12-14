using System;
using System.Diagnostics;
using System.IO;
using System.Threading;
using System.Windows.Forms;

namespace WebJku
{
    internal static class Program
    {
        [STAThread]
        private static void Main()
        {
            RunSingleInstance(@"Local\webjku-ui", () =>
            {
                Application.EnableVisualStyles();
                Application.SetCompatibleTextRenderingDefault(false);
                try
                {
                    using (var form = new MainForm())
                    {
                        Application.Run(form);
                        return form.RelaunchAfterUpdate;
                    }
                }
                catch (Exception error)
                {
                    MessageBox.Show("웹쫀쿠 UI를 시작하지 못했습니다.\n" + error.Message,
                        "웹쫀쿠 시작 실패", MessageBoxButtons.OK, MessageBoxIcon.Error);
                    return false;
                }
            }, () =>
            {
                try
                {
                    var executable = Application.ExecutablePath;
                    using (var next = Process.Start(new ProcessStartInfo
                    {
                        FileName = executable, WorkingDirectory = Path.GetDirectoryName(executable),
                        UseShellExecute = false
                    }))
                    {
                        if (next == null) throw new InvalidOperationException("UI 프로세스를 시작하지 못했습니다.");
                    }
                }
                catch (Exception error)
                {
                    MessageBox.Show("서버 업데이트는 완료되었지만 UI 자동 시작에 실패했습니다. webjku.exe를 실행하세요.\n" + error.Message,
                        "웹쫀쿠 업데이트", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
            }, () => MessageBox.Show("웹쫀쿠 UI가 이미 실행 중입니다.", "웹쫀쿠 UI",
                MessageBoxButtons.OK, MessageBoxIcon.Information));
        }

        // The updated process must start only after this instance releases its mutex.
        internal static void RunSingleInstance(string name, Func<bool> run, Action relaunch, Action duplicate)
        {
            bool created;
            bool restart = false;
            using (var mutex = new Mutex(true, name, out created))
            {
                if (!created)
                {
                    duplicate();
                    return;
                }
                try { restart = run(); }
                finally { mutex.ReleaseMutex(); }
            }
            if (restart) relaunch();
        }
    }
}
