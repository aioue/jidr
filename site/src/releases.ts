// The Releases page's copy. The releases themselves come from GitHub when the
// site builds (config.ts). `highlights` is optional: a version without one
// shows the feature list of its release notes instead.
import type { Locale } from "./i18n";

const en = {
  title: "Releases · Jidr",
  description: "What's new in each version of Jidr, the free, open-source Android emulator for Mac, Linux and Windows.",
  heading: "Releases",
  lead: (count: number) => `${count} releases so far. Update with Homebrew, or install the new file over the old one.`,
  latest: "Latest",
  get: "Download",
  all: (count: number) => `Every change (${count})`,
  added: "Added",
  fixed: "Fixed",
  fixesOnly: "Fixes only.",
  packagingOnly: "Packaging fixes only. Nothing changed in the app.",
  github: "On GitHub",
};

export type ReleasesCopy = typeof en;

const ar: ReleasesCopy = {
  title: "الإصدارات · جذر",
  description: "الجديد في كل إصدار من جذر (Jidr)، محاكي أندرويد المجاني والمفتوح المصدر لماك ولينكس وويندوز.",
  heading: "الإصدارات",
  lead: (count) => `${count} إصدارًا حتى الآن. حدّث عبر Homebrew، أو ثبّت الملف الجديد فوق القديم.`,
  latest: "الأحدث",
  get: "التنزيل",
  all: (count) => `كل التغييرات (${count})، بالإنجليزية`,
  added: "أُضيف",
  fixed: "أُصلح",
  fixesOnly: "إصلاحات فقط.",
  packagingOnly: "إصلاحات في الحزم فقط، ولا تغيير في التطبيق.",
  github: "على GitHub",
};

export const releasesCopy: Record<Locale, ReleasesCopy> = { en, ar };

type Highlight = [title: string, points: string[]];

export const highlights: Record<string, Record<Locale, Highlight>> = {
  "0.14.0": {
    en: ["Tighter checks for agents and remote clients", ["An agent can no longer mark a device as its own, and a destructive command runs on exactly the device that was checked.", "Only a client on the same computer can turn on the webcam.", "Jidr warns when a proxy address is also the name of a saved host."]],
    ar: ["فحوص أدق للوكلاء والاتصالات البعيدة", ["لم يعد بإمكان وكيل أن ينسب جهازًا لنفسه، ويُنفَّذ الأمر الخطِر على الجهاز الذي جرى فحصه بعينه.", "لا يشغّل الكاميرا إلا عميل على الحاسوب نفسه.", "ينبّهك جذر حين يطابق عنوان الوكيل اسم حاسوب محفوظ."]],
  },
  "0.13.0": {
    en: ["Split APKs, and a long list of fixes", ["Install an app that comes as a base APK and its splits.", "Hibernated devices and agent leases survive a restart of Jidr's background service.", "Clearer reasons when an install fails."]],
    ar: ["ملفات APK المجزّأة، وقائمة طويلة من الإصلاحات", ["ثبّت تطبيقًا يأتي كملف APK أساسي مع أجزائه.", "تبقى الأجهزة المُسبتة وحجوزات الوكلاء بعد إعادة تشغيل خدمة جذر الخلفية.", "أسباب أوضح حين يفشل التثبيت."]],
  },
  "0.12.0": {
    en: ["Devices on another computer, and a Windows installer", ["Run devices on another Mac or Linux machine and use them from this one, over ssh or with one-time pairing over TLS.", "One MCP server reaches every saved host, and can pick the one with the most room.", "The desktop app for Windows, in a per-user MSI.", "Live screens for emulators, USB phones and iOS simulators."]],
    ar: ["أجهزة على حاسوب آخر، ومثبِّت لويندوز", ["شغّل الأجهزة على ماك أو لينكس آخر واستخدمها من حاسوبك، عبر ssh أو باقتران لمرة واحدة عبر TLS.", "يصل خادم MCP واحد إلى كل الحواسيب المحفوظة، ويختار أكثرها سعة.", "تطبيق سطح المكتب لويندوز في مثبِّت MSI لا يحتاج صلاحيات المدير.", "شاشات حيّة للمحاكيات وهواتف USB ومحاكيات iOS."]],
  },
  "0.11.0": {
    en: ["The desktop app on Linux", ["An AppImage, a .deb and a tarball for x86_64 Linux.", "Fingerprint tests: matching, wrong, dirty, partial and more.", "jidr doctor checks your computer and says what to fix."]],
    ar: ["تطبيق سطح المكتب على لينكس", ["AppImage و‎.deb وأرشيف tar للينكس x86_64.", "اختبارات البصمة: مطابقة وخاطئة ومتسخة وجزئية وغيرها.", "يفحص jidr doctor حاسوبك ويخبرك بما يحتاج إصلاحًا."]],
  },
  "0.10.0": {
    en: ["Slim iOS simulators", ["Turn off the background services a test doesn't need: about 1 GB per simulator instead of about 4.", "The memory budget counts what each simulator really uses."]],
    ar: ["محاكيات iOS مُخفَّفة", ["أوقف الخدمات الخلفية التي لا يحتاجها الاختبار: نحو 1 GB لكل محاكٍ بدل نحو 4.", "تحسب ميزانية الذاكرة ما يستهلكه كل محاكٍ فعلًا."]],
  },
  "0.9.0": {
    en: ["Android 17", ["Android 17 images, and minor API versions such as 36.1."]],
    ar: ["أندرويد 17", ["صور أندرويد 17، والإصدارات الفرعية مثل API 36.1."]],
  },
  "0.8.0": {
    en: ["iOS simulators next to Android", ["List, boot and drive Xcode's simulators from the app, the CLI and MCP.", "Agents can lease a simulator of their own.", "Screen recordings carry the device's sound."]],
    ar: ["محاكيات iOS إلى جانب أندرويد", ["اعرض محاكيات Xcode وشغّلها وتحكّم بها من التطبيق وسطر الأوامر وMCP.", "يستطيع كل وكيل حجز محاكٍ خاص به.", "تسجيلات الشاشة تتضمن صوت الجهاز."]],
  },
  "0.7.0": {
    en: ["Synced folders and game controllers", ["Keep a folder on your computer copied to the device.", "Play on the device with a controller connected to your computer."]],
    ar: ["مجلدات متزامنة ويد تحكّم", ["أبقِ مجلدًا على حاسوبك منسوخًا إلى الجهاز.", "العب على الجهاز بيد تحكّم موصولة بحاسوبك."]],
  },
  "0.6.0": {
    en: ["USB phones, and the app in five languages", ["Android phones on USB show up next to your emulators.", "The app in Arabic, Spanish, Simplified Chinese and Brazilian Portuguese.", "Drop a Magisk module on a device to install it.", "Change the Android ID that apps read, and break DNS on purpose."]],
    ar: ["هواتف USB، والتطبيق بخمس لغات", ["تظهر هواتف أندرويد الموصولة عبر USB إلى جانب محاكياتك.", "التطبيق بالعربية والإسبانية والصينية المبسّطة والبرتغالية البرازيلية.", "أفلت وحدة Magisk على جهاز لتثبيتها.", "غيّر Android ID الذي تقرؤه التطبيقات، وعطّل DNS عمدًا."]],
  },
  "0.5.0": {
    en: ["Packet loss, and rooted devices for agents", ["Drop a share of the device's packets to test a bad connection.", "Hand out clones of a Magisk-rooted device.", "The app shows the memory budget and the devices agents hold."]],
    ar: ["فقدان الحزم، وأجهزة بجذر كامل للوكلاء", ["أسقط نسبة من حزم الجهاز لاختبار اتصال سيئ.", "وزّع نسخًا من جهاز بجذر Magisk.", "يعرض التطبيق ميزانية الذاكرة والأجهزة التي يحجزها الوكلاء."]],
  },
  "0.4.0": {
    en: ["Full screen, a shell and a microphone", ["A full-screen device window.", "jidr shell: an interactive shell that also runs scripts.", "Play an audio file into the device's microphone.", "A writable /system on Shell-root devices."]],
    ar: ["ملء الشاشة وShell وميكروفون", ["نافذة الجهاز بملء الشاشة.", "الأمر jidr shell: واجهة أوامر تفاعلية تشغّل السكربتات أيضًا.", "شغّل ملفًا صوتيًا في ميكروفون الجهاز.", "ملفات ‎/system قابلة للكتابة على الأجهزة ذات جذر Shell."]],
  },
  "0.3.0": {
    en: ["Many devices on one computer", ["Hibernate a device to free its memory, and resume it in seconds.", "A memory budget for running devices, and a lean profile.", "Throwaway clones for agents and CI.", "Trust Burp's or mitmproxy's certificate, and set the device's proxy."]],
    ar: ["أجهزة كثيرة على حاسوب واحد", ["أسبِت الجهاز لتحرير ذاكرته، واستأنفه في ثوانٍ.", "ميزانية ذاكرة للأجهزة العاملة، وملف عتاد خفيف.", "نسخ مؤقتة للوكلاء وCI.", "ثِق بشهادة Burp أو mitmproxy، واضبط وكيل الجهاز."]],
  },
  "0.2.0": {
    en: ["Update checks", ["Check for updates compares your version with the latest release."]],
    ar: ["التحقق من التحديثات", ["يقارن التطبيق إصدارك بأحدث إصدار."]],
  },
  "0.1.0": {
    en: ["The first release", ["Virtual Android devices on Apple Silicon Macs, with Shell root and Magisk.", "GPS routes, network, battery, sensors, calls and SMS.", "Snapshots, screenshots and recordings.", "The desktop app, the CLI and the MCP server."]],
    ar: ["الإصدار الأول", ["أجهزة أندرويد افتراضية على ماك بمعالج Apple Silicon، مع جذر Shell وMagisk.", "مسارات GPS والشبكة والبطارية والحسّاسات والمكالمات والرسائل.", "اللقطات ولقطات الشاشة والتسجيل.", "تطبيق سطح المكتب وسطر الأوامر وخادم MCP."]],
  },
};
