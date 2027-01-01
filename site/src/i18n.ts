// Page copy in English and Arabic (D33). The English is the design's copy
// (the Workbench landing design); the Arabic follows its RTL hero.
// Strings ending in `Html`, and feature bodies, carry inline markup and render
// with set:html.
//
// What depicts the app (the devices, the Library capture, the Rooted sheet, the
// agent transcript, commands) stays English on both pages (D33).

export const locales = ["en", "ar"] as const;
export type Locale = (typeof locales)[number];

const en = {
  lang: "en",
  // The language's own name, shown in the language menu.
  name: "English",
  dir: "ltr",
  home: "/",
  ogLocale: "en_US",
  title: "Jidr: rooted Android emulators for Mac, Linux and Windows",
  description: {
    soon: "Jidr (جذر) is a free, open-source Android emulator for Mac, Linux and Windows with one-click rooted devices, a CLI and an MCP server for AI agents. On a Mac it also drives Xcode's iOS simulators, slimmed to about 1 GB of RAM each. Coming soon.",
    launch: "Jidr (جذر) is a free, open-source Android emulator for Mac, Linux and Windows with one-click rooted devices, a CLI and an MCP server for AI agents. On a Mac it also drives Xcode's iOS simulators, slimmed to about 1 GB of RAM each.",
  },
  ogImageAlt: "Jidr جذر: the Jidr symbol, a root growing into a phone outline",
  skip: "Skip to content",
  nav: {
    label: "Site",
    features: "Features",
    releases: "Releases",
    docs: "Docs",
    blog: "Blog",
    star: "Star",
    language: "Language",
    dark: "Dark mode",
  },
  hero: {
    titleHtml: "Android on Mac, Linux and Windows.<br />Rooted in a minute.",
    lede: "Pick Full root and Magisk is set up and verified for you. A desktop app, a CLI and an MCP server, free and open source.",
    star: "Star on GitHub",
    sponsor: "Sponsor",
    download: "Download for",
    // Each platform's name and the shortest true requirement.
    platforms: [
      ["mac", "Mac", "Apple Silicon"],
      ["linux", "Linux", "x86_64"],
      ["windows", "Windows", "11, x64"],
    ],
    meta: (version: string, downloads: string) => `v${version}, ${downloads}+ downloads`,
    soon: "Coming soon",
    devicesLabel: "Three Jidr devices standing side by side: a phone with no root, a phone with full root and a tablet with shell root",
  },
  root: {
    modes: {
      none: ["No root", "Stock Android."],
      shell: ["Shell root", "adb root, after every boot."],
    },
    title: "Full root goes all the way down.",
    lead: "Jidr does the patching you would otherwise do by hand, then checks that su really works before it says Rooted.",
    steps: [
      ["Download Magisk 30.7", ""],
      ["Patch the boot image", "The original is kept."],
      ["Reboot", "About 40 s."],
      ["Install the Magisk app", ""],
      ["Verify", "<code>su -c id</code> has to answer <code>uid=0(root)</code>."],
    ],
    sheetLabel: "Jidr's Rooted sheet: Magisk 30.7, app installed, boot image patched, original kept, 5 of 5 steps",
    failure: "If a step fails you see which one and why, with the log, and one click puts the device back the way it was.",
    integrity: "Rooted emulators can't pass Play Integrity. Jidr says so wherever it matters.",
  },
  features: {
    title: "Everything you test on, nothing to pay",
    library: ["One library for every device", "Emulators, your Xcode simulators and Android phones on USB sit in one list, with their status and root mode in view."],
    libraryAlt: "The Jidr app: a list of devices with their root badges, and one device's Android version, hardware, root health and snapshots",
    platforms: ["Mac. Linux. Windows.", "The same desktop app, CLI and MCP server on all three.", "Get Jidr"],
    gps: ["GPS and route replay", "Set a point on the map or replay a GPX/KML route at 1×, 2× or 4×."],
    sensors: ["Sensors", "Battery, rotation, light, fingerprint, clipboard and microphone, set by hand or by script."],
    network: ["Bad networks on demand", "Speed and delay from LTE down to GSM. On rooted devices with Android 12 or later, packet loss and bad DNS too."],
    snapshots: ["Snapshots", "Save and restore states. Each snapshot remembers the root mode it was taken in."],
    more: "All features",
    commands: ["Every button is a command", "Create, boot, test and destroy devices headless in CI. Every command has <code>--json</code>, and agents get the same actions as MCP tools."],
  },
  simulators: {
    title: "Building for iOS too? Slim simulators, about 1 GB each.",
    lead: "On a Mac with Xcode, Jidr lists, boots and drives your iOS simulators from the same app, CLI and MCP server as your Android devices. Slim turns off about 170 background services a test run doesn't need, so a simulator uses about 1 GB of RAM instead of about 4 GB, and more of them fit on one Mac.",
    usageLabel: "RAM per booted simulator",
    stock: "Stock simulator",
    stockSize: "~4 GB",
    slim: "Slim simulator",
    slimSize: "~1 GB",
    proof: [
      ["Mac", "16 GB, Apple Silicon"],
      ["Booted at once", "4 slim + 1 stock"],
      ["RAM budget used", "8.6 of 12 GB"],
    ],
    works: "Tap, swipe, type, the UI tree, installs, screenshots, recordings, location, permissions and simulated push notifications all work slim. The RAM budget counts what each simulator really uses.",
    needs: "Needs a Mac with Xcode and iOS 18.5 or later. Unslim it when a test needs push from APNs, StoreKit, iCloud or Siri.",
  },
  compare: {
    title: "Genymotion's paid features, free",
    lead: "The things you pay for elsewhere are part of Jidr, under an open-source licence.",
    head: ["Feature", "Genymotion Desktop", "Jidr"],
    rows: ["CLI automation", "Network profiles (speed, delay)", "GPS route replay", "Quick boot", "Root toggle (Android 12+)"],
    paid: "Paid plan",
    free: "Free",
    fine: "Plans checked 30 December 2026; see genymotion.com for current pricing. Genymotion is a trademark of its owner. Jidr is not affiliated with Genymotion.",
    more: "Full comparison with Genymotion Desktop →",
  },
  agents: {
    title: "Let an agent drive. Watch it work.",
    lead: "Add Jidr to Claude or any MCP client and the agent can see and operate a device while you watch the device window. The device shows Busy · in use by agent. On a Mac with Xcode, simulator_lease gives each session a slim iOS simulator of its own.",
    tools: [
      ["screenshot", "PNG of the screen"],
      ["tap", "x, y on the screenshot"],
      ["type_text", "text into the focused field"],
      ["ui_dump", "the current view hierarchy"],
      ["logcat_tail", "recent log lines, filtered"],
    ],
    client: "Claude Code",
    sessionLabel: "Example agent session",
  },
  cli: {
    title: "A few lines in CI",
    leadHtml: "Create a device, root it, run your tests, throw it away. Add <code>--json</code> to any command for output a script can read.",
    terminal: "Terminal",
  },
  download: {
    title: "Get Jidr",
    lead: "Free, with no account and no telemetry. On first launch Jidr finds or downloads the Android SDK, after you accept Google's license.",
    platforms: {
      mac: ["Mac", "macOS 14 or later on Apple Silicon.", "iOS simulators also need Xcode."],
      linux: ["Linux", "x86_64 with KVM and glibc 2.35 or later.", "Also as a tarball in the release."],
      windows: ["Windows", "Windows 11 on x64, with the Windows Hypervisor Platform on.", "The installer isn't signed yet, so SmartScreen may warn you: check the SHA-256 first."],
    },
    files: { dmg: "Download DMG", appimage: "Download AppImage", deb: "Download .deb", msi: "Download MSI" },
    size: (mb: string) => `${mb} MB`,
    sha: "SHA-256",
    setup: "Setup steps",
    brew: "Or with Homebrew",
    winget: "Or with winget, on Windows",
    all: "What's new in each release",
    signing: "Code signing policy (SignPath Foundation)",
  },
  copy: { label: "Copy", done: "Copied" },
  docs: {
    title: "Docs",
    note: "",
    items: [
      ["/docs/getting-started/", "Getting started", "Install, accept the SDK license, create your first device."],
      ["/docs/root/", "Root modes", "None, Shell root, Full root, and what Play Integrity means for you."],
      ["/docs/cli/", "CLI reference", "Every command, flag and JSON shape."],
      ["/docs/mcp/", "MCP tools", "Connect Claude and other agents. Tool list and examples."],
      ["/docs/ios-simulators/", "iOS simulators", "Lease, drive and slim Xcode's simulators."],
    ],
  },
  sponsors: {
    title: "Sponsors keep Jidr free",
    lead: "Jidr has no paid tier and no accounts. Sponsorship pays for the work.",
    sponsor: "Sponsor Jidr",
    star: "Star on GitHub",
  },
  footer: {
    licences: "App: GPL-3.0; CLI and daemon: Apache-2.0",
    source: "Source on GitHub",
    x: "On X:",
    blog: "Blog",
    copyright: "© 2026 Jidr contributors",
    analytics: "This site counts visits with cookieless PostHog. The app sends nothing.",
    downloaded: "Downloaded on your computer",
    downloadedItems: [
      "Android Emulator and system images: Google, under the Android SDK License, accepted in the app",
      "Magisk: GPL-3.0",
    ],
    builtWith: "Built with",
    builtWithItems: [
      "Slint: GPL-3.0",
      "Lucide icons: ISC",
      "Geist, Geist Mono, Noto Kufi Arabic: OFL-1.1",
      "Map data © OpenStreetMap contributors, ODbL",
    ],
    trademarks: "Trademarks",
    trademarkItems: [
      "Android is a trademark of Google LLC.",
      "Apple and Xcode are trademarks of Apple Inc.",
      "Jidr is not affiliated with Apple, Google or Genymotion.",
    ],
  },
};

export type Strings = typeof en;

const ar: Strings = {
  lang: "ar",
  name: "العربية",
  dir: "rtl",
  home: "/ar/",
  ogLocale: "ar_AR",
  title: "جذر: محاكيات أندرويد بصلاحيات الجذر لماك ولينكس وويندوز",
  description: {
    soon: "جذر (Jidr) محاكي أندرويد مجاني ومفتوح المصدر لماك ولينكس وويندوز، مع أجهزة بصلاحيات الجذر بنقرة واحدة، وأداة سطر أوامر، وخادم MCP لوكلاء الذكاء الاصطناعي. وعلى جهاز ماك يشغّل أيضًا محاكيات iOS من Xcode مُخفَّفةً إلى نحو 1 GB من الذاكرة لكل منها. قريبًا.",
    launch: "جذر (Jidr) محاكي أندرويد مجاني ومفتوح المصدر لماك ولينكس وويندوز، مع أجهزة بصلاحيات الجذر بنقرة واحدة، وأداة سطر أوامر، وخادم MCP لوكلاء الذكاء الاصطناعي. وعلى جهاز ماك يشغّل أيضًا محاكيات iOS من Xcode مُخفَّفةً إلى نحو 1 GB من الذاكرة لكل منها.",
  },
  ogImageAlt: "جذر Jidr: رمز جذر، جذرٌ ينمو على هيئة هاتف",
  skip: "انتقل إلى المحتوى",
  nav: {
    label: "الموقع",
    features: "الميزات",
    releases: "الإصدارات",
    docs: "التوثيق",
    blog: "المدونة",
    star: "نجمة",
    language: "اللغة",
    dark: "الوضع الداكن",
  },
  hero: {
    titleHtml: "أندرويد على ماك ولينكس وويندوز.<br />بصلاحيات الجذر في دقيقة.",
    lede: "اختر «جذر كامل» ويُثبَّت Magisk ويُتحقَّق منه نيابةً عنك. تطبيق سطح مكتب وأداة سطر أوامر وخادم MCP، مجانًا وبمصدر مفتوح.",
    star: "ضع نجمة على GitHub",
    sponsor: "ادعم جذر",
    download: "نزّله على",
    platforms: [
      ["mac", "ماك", "Apple Silicon"],
      ["linux", "لينكس", "x86_64"],
      ["windows", "ويندوز", "11، x64"],
    ],
    meta: (version: string, downloads: string) => `الإصدار ${version}، أكثر من ${downloads} تنزيل`,
    soon: "قريبًا",
    devicesLabel: "ثلاثة أجهزة في جذر جنبًا إلى جنب: هاتف بلا جذر، وهاتف بجذر كامل، وجهاز لوحي بجذر Shell",
  },
  root: {
    modes: {
      none: ["بلا جذر", "أندرويد كما هو."],
      shell: ["جذر Shell", "adb root بعد كل إقلاع."],
    },
    title: "الجذر الكامل يصل إلى العمق.",
    lead: "يتولى جذر الترقيع الذي كنت ستجريه بيدك، ثم يتحقق من أن su يعمل فعلًا قبل أن يعرض شارة Rooted.",
    steps: [
      ["تنزيل Magisk 30.7", ""],
      ["ترقيع صورة الإقلاع", "مع الاحتفاظ بالأصلية."],
      ["إعادة التشغيل", "نحو 40 ثانية."],
      ["تثبيت تطبيق Magisk", ""],
      ["التحقق", "يجب أن يجيب <code>su -c id</code> بـ <code>uid=0(root)</code>."],
    ],
    sheetLabel: "نافذة Rooted في جذر: Magisk 30.7، والتطبيق مثبَّت، وصورة الإقلاع مرقَّعة مع الاحتفاظ بالأصلية، و5 من 5 خطوات",
    failure: "إن تعثّرت خطوة، ترى أيّها ولماذا مع السجل، وبنقرة واحدة يعود الجهاز كما كان.",
    integrity: "المحاكيات ذات صلاحيات الجذر لا تجتاز فحص Play Integrity، وجذر ينبّهك إلى ذلك حيثما يهمّ.",
  },
  features: {
    title: "كل ما تختبر عليه، دون أن تدفع شيئًا",
    library: ["مكتبة واحدة لكل أجهزتك", "المحاكيات ومحاكيات Xcode وهواتف أندرويد الموصولة عبر USB في قائمة واحدة، مع حالة كل جهاز ووضع جذره."],
    libraryAlt: "تطبيق جذر: قائمة أجهزة مع شارات الجذر، وتفاصيل جهاز واحد: إصدار أندرويد والعتاد وحالة الجذر واللقطات",
    platforms: ["ماك. لينكس. ويندوز.", "تطبيق سطح المكتب وسطر الأوامر وخادم MCP نفسها على الأنظمة الثلاثة.", "نزّل جذر"],
    gps: ["GPS وإعادة تشغيل المسارات", "حدّد نقطة على الخريطة، أو أعد تشغيل مسار GPX/KML بسرعة 1× أو 2× أو 4×."],
    sensors: ["الحسّاسات", "البطارية والتدوير والإضاءة والبصمة والحافظة والميكروفون، يدويًا أو بسكربت."],
    network: ["شبكة سيئة عند الطلب", "سرعة وتأخير من LTE حتى GSM. وعلى الأجهزة ذات صلاحيات الجذر بأندرويد 12 فأحدث، فقدان الحزم وأعطال DNS أيضًا."],
    snapshots: ["اللقطات", "احفظ حالات الجهاز واستعدها. كل لقطة تتذكر وضع الجذر الذي التُقطت فيه."],
    more: "كل الميزات",
    commands: ["كل زر هو أمر", "أنشئ الأجهزة وشغّلها واختبرها واحذفها دون واجهة في CI. كل أمر يقبل <code>--json</code>، وللوكلاء الأفعال نفسها كأدوات MCP."],
  },
  simulators: {
    title: "تطوّر لـ iOS أيضًا؟ محاكيات مُخفَّفة، نحو 1 GB لكل منها.",
    lead: "على جهاز ماك مع Xcode، يعرض جذر محاكيات iOS لديك ويشغّلها ويتحكم بها من التطبيق وسطر الأوامر وخادم MCP نفسها التي تدير بها أجهزة أندرويد. يوقف التخفيف نحو 170 خدمة خلفية لا يحتاجها الاختبار، فيستهلك المحاكي نحو 1 GB من الذاكرة بدل نحو 4 GB، ويتسع جهاز ماك واحد لعدد أكبر منها.",
    usageLabel: "الذاكرة لكل محاكٍ قيد التشغيل",
    stock: "محاكٍ عادي",
    stockSize: "~4 GB",
    slim: "محاكٍ مُخفَّف",
    slimSize: "~1 GB",
    proof: [
      ["جهاز ماك", "16 GB، Apple Silicon"],
      ["قيد التشغيل معًا", "4 مُخفَّفة + 1 عادي"],
      ["المستخدَم من ميزانية الذاكرة", "8.6 من 12 GB"],
    ],
    works: "النقر والسحب والكتابة وشجرة الواجهة وتثبيت التطبيقات ولقطات الشاشة والتسجيل والموقع والأذونات والإشعارات المحاكاة كلها تعمل على المحاكي المُخفَّف. وتحسب ميزانية الذاكرة ما يستهلكه كل محاكٍ فعلًا.",
    needs: "يتطلب جهاز ماك مع Xcode وiOS 18.5 أو أحدث. ألغِ التخفيف حين يحتاج الاختبار إشعارات APNs أو StoreKit أو iCloud أو Siri.",
  },
  compare: {
    title: "ميزات Genymotion المدفوعة، مجانًا",
    lead: "ما تدفع مقابله في مكان آخر جزءٌ من جذر، برخصة مفتوحة المصدر.",
    head: ["الميزة", "Genymotion Desktop", "جذر"],
    rows: ["أتمتة سطر الأوامر", "ملفات الشبكة (السرعة والتأخير)", "إعادة تشغيل مسارات GPS", "الإقلاع السريع", "تبديل الجذر (أندرويد 12 فأحدث)"],
    paid: "خطة مدفوعة",
    free: "مجانًا",
    fine: "راجعنا الخطط في 30 ديسمبر 2026؛ انظر genymotion.com للأسعار الحالية. Genymotion علامة تجارية لمالكها. جذر غير تابع لـ Genymotion.",
    more: "المقارنة الكاملة مع Genymotion Desktop (بالإنجليزية) ←",
  },
  agents: {
    title: "دع وكيلًا يقود، وراقبه وهو يعمل.",
    lead: "أضف جذر إلى Claude أو أي عميل MCP، فيرى الوكيل الجهاز ويشغّله بينما تتابع نافذة الجهاز. ويظهر على الجهاز أن الوكيل يستخدمه. وعلى جهاز ماك مع Xcode، تمنح simulator_lease كل جلسة محاكي iOS مُخفَّفًا خاصًا بها.",
    tools: [
      ["screenshot", "صورة PNG للشاشة"],
      ["tap", "نقرة عند x وy على اللقطة"],
      ["type_text", "نص في الحقل المحدد"],
      ["ui_dump", "شجرة الواجهة الحالية"],
      ["logcat_tail", "آخر أسطر السجل بعد التصفية"],
    ],
    client: "Claude Code",
    sessionLabel: "مثال على جلسة وكيل",
  },
  cli: {
    title: "بضعة أسطر في CI",
    leadHtml: "أنشئ جهازًا، وامنحه صلاحيات الجذر، وشغّل اختباراتك، ثم تخلّص منه. أضف <code>--json</code> إلى أي أمر لتحصل على مخرجات يقرؤها السكربت.",
    terminal: "الطرفية",
  },
  download: {
    title: "نزّل جذر",
    lead: "مجاني، بلا حساب وبلا تتبّع. عند أول تشغيل يعثر جذر على Android SDK أو ينزّله بعد أن تقبل رخصة Google.",
    platforms: {
      mac: ["ماك", "macOS 14 أو أحدث على Apple Silicon.", "محاكيات iOS تتطلب Xcode أيضًا."],
      linux: ["لينكس", "معالج x86_64 مع KVM وglibc 2.35 أو أحدث.", "ومتاح أيضًا كأرشيف tar ضمن الإصدار."],
      windows: ["ويندوز", "ويندوز 11 على x64 مع تفعيل Windows Hypervisor Platform.", "المثبِّت غير موقَّع بعد، فقد يحذّرك SmartScreen: تحقق من SHA-256 أولًا."],
    },
    files: { dmg: "نزّل DMG", appimage: "نزّل AppImage", deb: "نزّل ‎.deb", msi: "نزّل MSI" },
    size: (mb: string) => `${mb} MB`,
    sha: "SHA-256",
    setup: "خطوات الإعداد",
    brew: "أو عبر Homebrew",
    winget: "أو عبر winget على ويندوز",
    all: "الجديد في كل إصدار",
    signing: "سياسة توقيع الملفات (SignPath Foundation)",
  },
  copy: { label: "نسخ", done: "نُسخ" },
  docs: {
    title: "التوثيق",
    note: "التوثيق بالإنجليزية حاليًا.",
    items: [
      ["/docs/getting-started/", "البدء", "التثبيت، وقبول رخصة SDK، وإنشاء أول جهاز."],
      ["/docs/root/", "أوضاع الجذر", "بلا جذر، وجذر Shell، وجذر كامل، وما يعنيه Play Integrity لك."],
      ["/docs/cli/", "مرجع سطر الأوامر", "كل أمر وخيار وبنية JSON."],
      ["/docs/mcp/", "أدوات MCP", "اربط Claude والوكلاء الآخرين. قائمة الأدوات وأمثلة."],
      ["/docs/ios-simulators/", "محاكيات iOS", "احجز محاكيات Xcode وتحكّم بها وخفّفها."],
    ],
  },
  sponsors: {
    title: "الرعاة يُبقون جذر مجانيًا",
    lead: "لا خطة مدفوعة في جذر ولا حسابات. الرعاية تموّل العمل.",
    sponsor: "ادعم جذر",
    star: "ضع نجمة على GitHub",
  },
  footer: {
    licences: "التطبيق: GPL-3.0؛ سطر الأوامر والخدمة الخلفية: Apache-2.0",
    source: "المصدر على GitHub",
    x: "على X:",
    blog: "المدونة (بالإنجليزية)",
    copyright: "© 2026 مساهمو جذر",
    analytics: "يحصي هذا الموقع الزيارات عبر PostHog دون ملفات تعريف الارتباط. التطبيق لا يرسل شيئًا.",
    downloaded: "يُنزَّل على جهازك",
    downloadedItems: [
      "محاكي Android وصور النظام: من Google، وفق رخصة Android SDK التي تقبلها داخل التطبيق",
      "Magisk: GPL-3.0",
    ],
    builtWith: "مبني باستخدام",
    builtWithItems: [
      "Slint: GPL-3.0",
      "أيقونات Lucide: ISC",
      "Geist وGeist Mono وNoto Kufi Arabic: OFL-1.1",
      "بيانات الخريطة © مساهمو OpenStreetMap، ODbL",
    ],
    trademarks: "العلامات التجارية",
    trademarkItems: [
      "Android علامة تجارية لشركة Google LLC.",
      "Apple وXcode علامتان تجاريتان لشركة Apple Inc.",
      "جذر غير تابع لـ Apple ولا لـ Google ولا لـ Genymotion.",
    ],
  },
};

const all: Record<Locale, Strings> = { en, ar };

/** The copy for `Astro.currentLocale` (English when it's unset). */
export function strings(locale: string | undefined): Strings {
  return all[(locale as Locale) ?? "en"] ?? en;
}

// The pages that exist in every language, relative to each language's home.
const translatedPages = ["", "features/", "releases/"];

/** The page at `path` in every language, or nothing when it's English-only. */
export function versions(path: string) {
  const page = translatedPages.find((p) => locales.some((l) => strings(l).home + p === path));
  return page === undefined ? [] : locales.map((l) => ({ lang: l, href: strings(l).home + page }));
}

/** Every translated page's versions, for the sitemap. */
export const translations = translatedPages.map((p) => versions(en.home + p));
