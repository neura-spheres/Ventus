// One STA per legacy tab, in a separate process. No ObjectForScripting,
// window.external bridge, shell commands or access to the Ventus IPC channel.
using System;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32;

internal sealed class LegacyHost : Panel
{
    private readonly IntPtr parent;
    private readonly Uri start;
    private readonly WebBrowser page = new WebBrowser();
    private readonly Label notice = new Label();
    private readonly TextWriter output;
    private bool started;
    private string lastState;

    [DllImport("user32.dll")]
    private static extern IntPtr GetParent(IntPtr hwnd);

    protected override CreateParams CreateParams
    {
        get {
            CreateParams cp = base.CreateParams;
            cp.Parent = parent;
            cp.Style |= 0x40000000; // WS_CHILD, no separate top-level window
            return cp;
        }
    }

    private LegacyHost(IntPtr owner, Uri url, TextWriter writer)
    {
        parent = owner;
        start = url;
        output = writer;
        Visible = false;
        page.Dock = DockStyle.Fill;
        page.AllowWebBrowserDrop = false;
        page.IsWebBrowserContextMenuEnabled = false;
        page.WebBrowserShortcutsEnabled = false;
        page.NewWindow += delegate(object sender, System.ComponentModel.CancelEventArgs e) {
            e.Cancel = true;
            Warn("Pop-up blocked. Use Edge for sites that require a separate window.");
        };
        page.Navigating += delegate(object sender, WebBrowserNavigatingEventArgs e) {
            if (!Allowed(e.Url) && !(e.Url != null && e.Url.OriginalString == "about:blank")) {
                e.Cancel = true;
                Warn("Navigation outside this site was blocked. Open the destination in a normal tab.");
            }
        };
        page.Navigated += delegate { CheckLocation(); };
        page.DocumentCompleted += delegate { CheckLocation(); };
        page.DocumentTitleChanged += delegate { Publish(); };
        page.CanGoBackChanged += delegate { Publish(); };
        page.CanGoForwardChanged += delegate { Publish(); };
        notice.Dock = DockStyle.Top;
        notice.Height = 42;
        notice.TextAlign = ContentAlignment.MiddleCenter;
        notice.BackColor = Color.LemonChiffon;
        notice.Visible = false;
        notice.Click += delegate { notice.Visible = false; };
        Controls.Add(page);
        Controls.Add(notice);
    }

    private bool Allowed(Uri u)
    {
        return u != null && u.IsAbsoluteUri && u.Scheme == start.Scheme &&
            u.IdnHost == start.IdnHost && u.Port == start.Port && u.UserInfo.Length == 0;
    }

    private void Warn(string message)
    {
        notice.Text = message + "  (Click to dismiss)";
        notice.Visible = true;
    }

    // Some server redirects don't raise another BeforeNavigate2. Never keep
    // showing a different top-level site under the original address.
    private void CheckLocation()
    {
        Uri current = page.Url;
        if (current != null && !Allowed(current) && current.OriginalString != "about:blank")
            Environment.Exit(4);
        Publish();
    }

    private static string Encode(string s)
    {
        return Convert.ToBase64String(Encoding.UTF8.GetBytes(s));
    }

    private void Publish()
    {
        Uri url = page.Url;
        if (!Allowed(url)) return;
        string title = page.DocumentTitle ?? "";
        if (title.Length > 512) title = title.Substring(0, 512);
        string state = Encode(url.AbsoluteUri) + " " + Encode(title) + " " +
            (page.CanGoBack ? "1" : "0") + (page.CanGoForward ? "1" : "0");
        if (state != lastState) {
            lastState = state;
            output.WriteLine(state);
        }
    }

    private void Command(string command)
    {
        if (command == "hide") { Hide(); return; }
        if (command == "back") { if (page.CanGoBack) page.GoBack(); return; }
        if (command == "forward") { if (page.CanGoForward) page.GoForward(); return; }
        if (command == "reload") { page.Refresh(WebBrowserRefreshOption.Completely); return; }
        if (command == "stop") { page.Stop(); return; }
        string[] rect = command.Split(' ');
        if (rect.Length != 4) return;
        SetBounds(int.Parse(rect[0]), int.Parse(rect[1]), int.Parse(rect[2]), int.Parse(rect[3]));
        if (!Visible) {
            Show();
            SendToBack();
        }
        if (!started) {
            started = true;
            page.Navigate(start);
        }
    }

    [STAThread]
    private static int Main(string[] args)
    {
        try {
            if (args.Length != 1) return 1;
            IntPtr owner = new IntPtr(long.Parse(args[0]));
            var input = new StreamReader(Console.OpenStandardInput(), Encoding.ASCII);
            var writer = new StreamWriter(Console.OpenStandardOutput(), Encoding.ASCII);
            writer.AutoFlush = true;
            var url = new Uri(Encoding.UTF8.GetString(Convert.FromBase64String(input.ReadLine())));
            if (owner == IntPtr.Zero || (url.Scheme != "http" && url.Scheme != "https") ||
                url.UserInfo.Length != 0 || url.Host.Length == 0) return 1;

            // Windows otherwise defaults embedded controls to IE7. Respect existing
            // settings and the page's own X-UA-Compatible and doctype directives.
            using (var key = Registry.CurrentUser.CreateSubKey(
                @"Software\Microsoft\Internet Explorer\Main\FeatureControl\FEATURE_BROWSER_EMULATION")) {
                string name = Path.GetFileName(Application.ExecutablePath);
                if (key.GetValue(name) == null) key.SetValue(name, 11000, RegistryValueKind.DWord);
            }
            Application.SetUnhandledExceptionMode(UnhandledExceptionMode.ThrowException);
            Application.EnableVisualStyles();
            using (var host = new LegacyHost(owner, url, writer)) {
                if (GetParent(host.Handle) != owner) return 2;
                var reader = new Thread(delegate() {
                    try {
                        string line;
                        while ((line = input.ReadLine()) != null)
                            host.BeginInvoke(new Action<string>(host.Command), line);
                    } finally {
                        // EOF also handles unexpected termination of the parent.
                        Environment.Exit(0);
                    }
                });
                reader.IsBackground = true;
                reader.Start();
                Application.Run();
            }
            return 0;
        } catch (Exception) {
            return 3;
        }
    }
}
