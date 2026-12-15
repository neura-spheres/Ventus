// One STA per legacy tab, in a separate process. No ObjectForScripting,
// window.external bridge, shell commands or access to the Ventus IPC channel.
using System;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32;

[ComImport, ComVisible(true), Guid("6D5140C1-7436-11CE-8034-00AA006009FA"),
 InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IComServiceProvider
{
    [PreserveSig]
    int QueryService(ref Guid guidService, ref Guid riid, out IntPtr ppvObject);
}

[ComImport, ComVisible(true), Guid("D2BC4C84-3F72-4a52-A604-7BCBF3982CBB"),
 InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface INewWindowManager
{
    [PreserveSig]
    int EvaluateNewWindow(
        [MarshalAs(UnmanagedType.LPWStr)] string pszUrl,
        [MarshalAs(UnmanagedType.LPWStr)] string pszName,
        [MarshalAs(UnmanagedType.LPWStr)] string pszUrlContext,
        [MarshalAs(UnmanagedType.LPWStr)] string pszFeatures,
        [MarshalAs(UnmanagedType.Bool)] bool fReplace,
        uint dwFlags,
        uint dwUserActionTime);
}

[ComImport, Guid("C4D244B0-D43E-11CF-893B-00AA00BDCE1A"),
 InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IDocHostShowUI
{
    [PreserveSig]
    int ShowMessage(IntPtr hwnd, [MarshalAs(UnmanagedType.LPWStr)] string text,
        [MarshalAs(UnmanagedType.LPWStr)] string caption, uint type,
        [MarshalAs(UnmanagedType.LPWStr)] string helpFile, uint helpContext, out int result);
    [PreserveSig]
    int ShowHelp(IntPtr hwnd, [MarshalAs(UnmanagedType.LPWStr)] string helpFile, uint command,
        uint data, Point mouse, [MarshalAs(UnmanagedType.IDispatch)] object hit);
}

public sealed class SafeWebBrowser : WebBrowser
{
    private static readonly Guid NewWindowManagerId =
        new Guid("D2BC4C84-3F72-4a52-A604-7BCBF3982CBB");
    private readonly Action<string, uint> onBlockedPopup;

    internal SafeWebBrowser(Action<string, uint> onBlocked)
    {
        onBlockedPopup = onBlocked;
    }

    protected override WebBrowserSiteBase CreateWebBrowserSiteBase()
    {
        return new SafeSite(this, onBlockedPopup);
    }

    [ComVisible(true)]
    private sealed class SafeSite : WebBrowserSite, IComServiceProvider, INewWindowManager, IDocHostShowUI
    {
        private readonly Action<string, uint> onBlockedPopup;

        public SafeSite(WebBrowser host, Action<string, uint> onBlocked) : base(host)
        {
            onBlockedPopup = onBlocked;
        }

        public int QueryService(ref Guid guidService, ref Guid riid, out IntPtr ppvObject)
        {
            if (guidService == NewWindowManagerId && riid == NewWindowManagerId) {
                ppvObject = Marshal.GetComInterfaceForObject(this, typeof(INewWindowManager));
                return 0; // S_OK
            }
            ppvObject = IntPtr.Zero;
            return unchecked((int)0x80004002); // E_NOINTERFACE
        }

        public int EvaluateNewWindow(string pszUrl, string pszName, string pszUrlContext,
            string pszFeatures, bool fReplace, uint dwFlags, uint dwUserActionTime)
        {
            if (onBlockedPopup != null) onBlockedPopup(pszUrl, dwFlags);
            return 1; // S_FALSE: block popup, showModalDialog and showModelessDialog
        }

        // window.close() asks "close this window?" through the host (MB_YESNO).
        // Answering No keeps the page; otherwise IE destroys the control and the
        // tab goes blank. alert/confirm (MB_OK/MB_OKCANCEL) stay with IE.
        public int ShowMessage(IntPtr hwnd, string text, string caption, uint type,
            string helpFile, uint helpContext, out int result)
        {
            result = 0;
            if ((type & 0xF) != 4) return 1; // S_FALSE
            result = 7; // IDNO
            return 0;
        }

        public int ShowHelp(IntPtr hwnd, string helpFile, uint command, uint data, Point mouse, object hit)
        {
            return 1;
        }
    }
}

internal sealed class LegacyHost : Panel
{
    private const string Prefix = "VENTUS_LEGACY ";
    private readonly IntPtr parent;
    private readonly Uri start;
    private readonly SafeWebBrowser page;
    private readonly Label notice = new Label();
    private readonly TextWriter output;
    private bool started;
    private string lastState;
    private HookProc dialogHook;

    private delegate IntPtr HookProc(int code, IntPtr wParam, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern IntPtr GetParent(IntPtr hwnd);

    [DllImport("user32.dll")]
    private static extern IntPtr SetWindowsHookEx(int idHook, HookProc fn, IntPtr module, uint threadId);

    [DllImport("user32.dll")]
    private static extern IntPtr CallNextHookEx(IntPtr hook, int code, IntPtr wParam, IntPtr lParam);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetClassName(IntPtr hwnd, StringBuilder name, int max);

    [DllImport("kernel32.dll")]
    private static extern uint GetCurrentThreadId();

    [DllImport("urlmon.dll")]
    private static extern int CoInternetSetFeatureEnabled(
        int featureEntry, uint dwFlags, [MarshalAs(UnmanagedType.Bool)] bool fEnable);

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
        page = new SafeWebBrowser(OpenPopup);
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
            if (!Allowed(e.Url) && !IsBlank(e.Url) && !IsInlineScript(e.Url)) {
                e.Cancel = true;
                Warn("Navigation outside this site was blocked. Open the destination in a normal tab.");
            }
        };
        page.Navigated += delegate(object sender, WebBrowserNavigatedEventArgs e) {
            CheckLocation(e.Url);
        };
        page.DocumentCompleted += delegate(object sender, WebBrowserDocumentCompletedEventArgs e) {
            CheckLocation(e.Url);
        };
        page.DocumentTitleChanged += delegate { Publish(); };
        page.CanGoBackChanged += delegate { Publish(); };
        page.CanGoForwardChanged += delegate { Publish(); };
        notice.Dock = DockStyle.Top;
        notice.Height = Math.Max(42, (int)Math.Ceiling(notice.Font.Height * 2.5));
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

    // about:blank, or IE's own error pages (res://ieframe.dll/...).
    private static bool IsBlank(Uri u)
    {
        return u != null && (u.OriginalString == "about:blank" || (u.IsAbsoluteUri && u.Scheme == "res"));
    }

    private Uri CurrentUrl()
    {
        try {
            return page.Url;
        } catch (COMException) {
            return null;
        } catch (InvalidOperationException) {
            return null;
        }
    }

    private bool IsInlineScript(Uri u)
    {
        return started && Allowed(CurrentUrl()) &&
            u != null && u.IsAbsoluteUri && u.Scheme == "javascript";
    }

    // Old apps open their main screen in a pop-up and close the login window.
    // Keep a same-site pop-up in this tab. Dialogs (NWMF_HTMLDIALOG) and other
    // sites stay blocked.
    private void OpenPopup(string url, uint flags)
    {
        Uri target;
        if ((flags & 0x20) == 0 && Uri.TryCreate(CurrentUrl() ?? start, url, out target) && Allowed(target)) {
            BeginInvoke(new Action(delegate { SafeCom(delegate { page.Navigate(target); }); }));
            return;
        }
        Warn("Pop-up blocked. Use Edge for sites that require a separate window.");
    }

    private void Warn(string message)
    {
        notice.Text = message + "  (Click to dismiss)";
        notice.Visible = true;
    }

    // Some server redirects don't raise another BeforeNavigate2. Check both the
    // top-level URL and the event's target URL so subframe 3xx redirects cannot
    // keep rendering a different origin inside the unsandboxed host.
    private void CheckLocation(Uri target)
    {
        Uri current = CurrentUrl();
        if (current != null && !Allowed(current) && !IsBlank(current))
            Environment.Exit(4);
        if (target != null && !Allowed(target) && !IsBlank(target) && !IsInlineScript(target))
            Environment.Exit(4);
        Publish();
    }

    private static string Encode(string s)
    {
        return Convert.ToBase64String(Encoding.UTF8.GetBytes(s));
    }

    private void Emit(string payload)
    {
        try {
            output.WriteLine(Prefix + payload);
        } catch (IOException) {
        } catch (ObjectDisposedException) {
        }
    }

    private void Publish()
    {
        Uri url = CurrentUrl();
        if (!Allowed(url)) return;
        string title = "";
        bool canBack = false;
        bool canForward = false;
        try {
            title = page.DocumentTitle ?? "";
            canBack = page.CanGoBack;
            canForward = page.CanGoForward;
        } catch (COMException) {
            return;
        } catch (InvalidOperationException) {
            return;
        }
        if (title.Length > 512) title = title.Substring(0, 512);
        string state = "P " + Encode(url.AbsoluteUri) + " " + Encode(title) + " " +
            (canBack ? "1" : "0") + (canForward ? "1" : "0");
        if (state != lastState) {
            lastState = state;
            Emit(state);
        }
    }

    private static void SafeCom(Action action)
    {
        try {
            action();
        } catch (COMException) {
        } catch (InvalidOperationException) {
        }
    }

    private void Command(string command)
    {
        if (command == "hide") { Hide(); return; }
        if (command == "back") { SafeCom(delegate { if (page.CanGoBack) page.GoBack(); }); return; }
        if (command == "forward") { SafeCom(delegate { if (page.CanGoForward) page.GoForward(); }); return; }
        if (command == "reload") {
            if (!started) {
                started = true;
                SafeCom(delegate { page.Navigate(start); });
            } else {
                SafeCom(delegate { page.Refresh(WebBrowserRefreshOption.Completely); });
            }
            return;
        }
        if (command == "stop") { SafeCom(delegate { page.Stop(); }); return; }
        string[] rect = command.Split(' ');
        if (rect.Length != 4) return;
        SetBounds(
            int.Parse(rect[0], CultureInfo.InvariantCulture),
            int.Parse(rect[1], CultureInfo.InvariantCulture),
            int.Parse(rect[2], CultureInfo.InvariantCulture),
            int.Parse(rect[3], CultureInfo.InvariantCulture));
        if (!Visible) {
            Show();
            SendToBack();
        }
        if (!started) {
            started = true;
            SafeCom(delegate { page.Navigate(start); });
        }
    }

    private static void EnableSecurityFeatures()
    {
        // WinForms WebBrowser leaves IE security feature controls off for custom
        // executables. Enable the standard process-level protections before creating
        // the control so this host is never weaker than IE11 / WPF WebBrowser.
        int[] features = {
            0,  // FEATURE_OBJECT_CACHING
            1,  // FEATURE_ZONE_ELEVATION
            2,  // FEATURE_MIME_HANDLING
            3,  // FEATURE_MIME_SNIFFING
            4,  // FEATURE_WINDOW_RESTRICTIONS
            5,  // FEATURE_WEBOC_POPUPMANAGEMENT
            6,  // FEATURE_BEHAVIORS
            7,  // FEATURE_DISABLE_MK_PROTOCOL
            8,  // FEATURE_LOCALMACHINE_LOCKDOWN
            9,  // FEATURE_SECURITYBAND
            10, // FEATURE_RESTRICT_ACTIVEXINSTALL
            11, // FEATURE_VALIDATE_NAVIGATE_URL
            12, // FEATURE_RESTRICT_FILEDOWNLOAD
            13, // FEATURE_ADDON_MANAGEMENT
            14, // FEATURE_PROTOCOL_LOCKDOWN
            15, // FEATURE_HTTP_USERNAME_PASSWORD_DISABLE
            16, // FEATURE_SAFE_BINDTOOBJECT
            17, // FEATURE_UNC_SAVEDFILECHECK
            25, // FEATURE_DISABLE_TELNET_PROTOCOL
            27, // FEATURE_BLOCK_INPUT_PROMPTS
        };
        foreach (int feature in features) {
            try {
                CoInternetSetFeatureEnabled(feature, 2u, true); // SET_FEATURE_ON_PROCESS
            } catch (Exception) {
            }
        }
    }

    // Block MSHTML dialog frames (showModalDialog and showModelessDialog).
    // Ordinary native alerts still need to run, even in a hidden tab.
    private void BlockHtmlDialogs()
    {
        IntPtr activeDialog = IntPtr.Zero;
        dialogHook = delegate(int code, IntPtr wParam, IntPtr lParam) {
            if (code == 3) { // HCBT_CREATEWND
                var name = new StringBuilder(64);
                GetClassName(wParam, name, name.Capacity);
                if (name.ToString() == "Internet Explorer_TridentDlgFrame") {
                    BeginInvoke(new Action<string>(Warn),
                        "Dialog blocked. Use Edge for sites that require a separate window.");
                    return new IntPtr(1); // Cancel the window
                }
            } else if (code == 5 && GetParent(wParam) == parent) { // HCBT_ACTIVATE
                // The popup may not be visible yet. Let Rust verify this HWND directly.
                activeDialog = wParam;
                Emit("D " + wParam.ToInt32().ToString(CultureInfo.InvariantCulture));
            } else if (code == 4 && wParam == activeDialog) { // HCBT_DESTROYWND
                activeDialog = IntPtr.Zero;
                // The hook runs before destruction. Report closure once Windows
                // has removed the popup and finished restoring its owner.
                BeginInvoke(new Action(delegate {
                    if (activeDialog == IntPtr.Zero) Emit("D 0");
                }));
            }
            return CallNextHookEx(IntPtr.Zero, code, wParam, lParam);
        };
        if (SetWindowsHookEx(5, dialogHook, IntPtr.Zero, GetCurrentThreadId()) == IntPtr.Zero) // WH_CBT
            throw new InvalidOperationException("Dialog hook unavailable");
    }

    private static bool IsForwardedShortcut(int vk, int mods, bool repeat)
    {
        bool ctrl = (mods & 1) != 0;
        bool shift = (mods & 2) != 0;
        bool alt = (mods & 4) != 0;
        if (repeat && !(ctrl && (vk == 0x09 || (shift && vk == 0x54)))) return false;
        if (alt && !ctrl) return !shift && (vk == 0x25 || vk == 0x27);
        if (alt) return false;
        if (ctrl) {
            switch (vk) {
                case 0x09: // Ctrl+Tab / Ctrl+Shift+Tab
                case 0x54: // Ctrl+T / Ctrl+Shift+T
                case 0x4E: // Ctrl+N / Ctrl+Shift+N
                case 0x57: // Ctrl+W
                case 0x4C: // Ctrl+L
                case 0x4B: // Ctrl+K
                case 0x44: // Ctrl+D
                case 0x52: // Ctrl+R / Ctrl+Shift+R
                case 0x74: // Ctrl+F5
                case 0xA8: // Ctrl+Refresh
                    return true;
                case 0x48: // Ctrl+H
                case 0x4A: // Ctrl+J
                case 0xBC: // Ctrl+,
                    return !shift;
                case 0x41: // Ctrl+Shift+A
                    return shift;
                default:
                    return !shift && ((vk >= 0x31 && vk <= 0x39) || (vk >= 0x61 && vk <= 0x69));
            }
        }
        return vk == 0x7A || vk == 0x74 || vk == 0xA8; // F11, F5, BrowserRefresh
    }

    private sealed class InputFilter : IMessageFilter
    {
        private readonly LegacyHost host;
        private int lastMove;

        internal InputFilter(LegacyHost owner)
        {
            host = owner;
        }

        public bool PreFilterMessage(ref Message m)
        {
            if (m.Msg == 0x0201 || m.Msg == 0x0204 || m.Msg == 0x0207) {
                host.Emit("M");
                return false;
            }
            if (m.Msg == 0x0200) {
                int now = Environment.TickCount;
                if (unchecked(now - lastMove) >= 150) {
                    lastMove = now;
                    host.Emit("H");
                }
                return false;
            }
            if (m.Msg != 0x0100 && m.Msg != 0x0104) return false;
            int vk = unchecked((int)m.WParam.ToInt64()) & 0xFFFF;
            bool repeat = (m.LParam.ToInt64() & (1L << 30)) != 0;
            Keys modifiers = Control.ModifierKeys;
            int mods = ((modifiers & Keys.Control) != 0 ? 1 : 0) |
                ((modifiers & Keys.Shift) != 0 ? 2 : 0) |
                ((modifiers & Keys.Alt) != 0 ? 4 : 0);
            if (!IsForwardedShortcut(vk, mods, repeat)) return false;
            host.Emit("K " + vk.ToString(CultureInfo.InvariantCulture) + " " +
                mods.ToString(CultureInfo.InvariantCulture) + " " + (repeat ? "1" : "0"));
            return true;
        }
    }

    [STAThread]
    private static int Main(string[] args)
    {
        try {
            if (args.Length != 1) return 1;
            IntPtr owner = new IntPtr(unchecked((int)long.Parse(args[0], CultureInfo.InvariantCulture)));
            var input = new StreamReader(Console.OpenStandardInput(), Encoding.ASCII);
            var writer = new StreamWriter(Console.OpenStandardOutput(), Encoding.ASCII);
            writer.AutoFlush = true;
            var url = new Uri(Encoding.UTF8.GetString(Convert.FromBase64String(input.ReadLine())));
            if (owner == IntPtr.Zero || (url.Scheme != "http" && url.Scheme != "https") ||
                url.UserInfo.Length != 0 || url.Host.Length == 0) return 1;

            // Windows otherwise defaults embedded controls to IE7. Respect existing
            // settings and the page's own X-UA-Compatible and doctype directives,
            // and degrade gracefully when Group Policy restricts HKCU FeatureControl.
            try {
                using (var key = Registry.CurrentUser.CreateSubKey(
                    @"Software\Microsoft\Internet Explorer\Main\FeatureControl\FEATURE_BROWSER_EMULATION")) {
                    string name = Path.GetFileName(Application.ExecutablePath);
                    if (key != null && key.GetValue(name) == null)
                        key.SetValue(name, 11000, RegistryValueKind.DWord);
                }
            } catch (Exception) {
            }
            EnableSecurityFeatures();
            Application.SetUnhandledExceptionMode(UnhandledExceptionMode.ThrowException);
            Application.EnableVisualStyles();
            using (var host = new LegacyHost(owner, url, writer)) {
                if (GetParent(host.Handle) != owner) return 2;
                host.BlockHtmlDialogs();
                var filter = new InputFilter(host);
                Application.AddMessageFilter(filter);
                try {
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
                } finally {
                    Application.RemoveMessageFilter(filter);
                }
            }
            return 0;
        } catch (Exception) {
            return 3;
        }
    }
}
