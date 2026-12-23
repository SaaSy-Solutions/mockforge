import { useState } from 'react';
import { Link } from 'react-router-dom';
import { Button } from '../ui/button';
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
  DialogClose,
} from '../ui/Dialog';
import {
  Tabs,
  TabsProvider,
  TabsList,
  TabsTrigger,
  TabsContent,
} from '../ui/Tabs';
import {
  HelpCircle,
  Rocket,
  Keyboard,
  MessageCircle,
  ExternalLink,
  Book,
} from 'lucide-react';
import { isCloudMode } from '../../utils/cloudMode';
import { docsUrl } from '../../utils/docsLinks';

// Kept in step with the registry's FAQ (handlers/faq.rs), which /faq shows.
const cloudFaqs: Faq[] = [
  {
    question: 'Which plans include hosted mocks?',
    answer: 'Free, Pro and Team: 1 mock on Free, 3 on Pro, unlimited on Team, with 10,000 / 250,000 / 1,000,000 requests a month.',
  },
  {
    question: 'Why is my hosted mock "quota exhausted" or answering HTTP 429?',
    answer: 'The mock works, but the monthly request allowance is spent, so its calls are refused. On Free this happens at 10,000 requests. Calls are answered again on the first of the month (UTC) or when you upgrade. A 429 on any other mock means it passed its per-second limit.',
  },
  {
    question: 'Why did my hosted mock fail, or stay on "deploying"?',
    answer: 'A mock cannot be called until it is active. The Events tab in its details says what happened, and a failed mock shows its reason on its row in Hosted Mocks. Fix the cause, then press Redeploy.',
  },
  {
    question: 'Why does my hosted mock accept calls without the API key my spec declares?',
    answer: 'Mocks created before credential checks existed have them turned off. Open Hosted Mocks and press "Turn on auth" on the mock. A mock on the shared runtime switches at once and keeps serving the spec it has; any other mock redeploys and loads its spec again from its URL.',
  },
];

interface Faq {
  question: string;
  answer: string;
  /** Needs a self-hosted MockForge; left out of the cloud app like its pages. */
  localOnly?: boolean;
}

// Questions about working in the app, which apply in both modes unless marked.
const appFaqs: Faq[] = [
  {
    question: 'How do I create a new workspace?',
    answer: 'Navigate to the Workspaces page and click the "New Workspace" button. Fill in the required details and click "Create".',
  },
  {
    question: 'How do I import fixtures from OpenAPI/Swagger?',
    answer: 'Go to the Import page, select "OpenAPI/Swagger" as the source, upload your spec file or provide a URL, and click "Import".',
  },
  {
    question: 'What are chains and how do I use them?',
    answer: 'Chains allow you to link multiple mock responses together in sequence. Create a chain in the Chains page and define the order of responses.',
  },
  {
    question: 'How do I view real-time logs?',
    answer: 'Visit the Logs page where you can see live request/response logs. Use filters to narrow down specific requests or services.',
  },
  {
    question: 'Can I export my workspace configuration?',
    answer: 'Yes! Go to the Workspaces page, select your workspace, and use the export option to download your configuration.',
    // Export writes to a path on the machine running MockForge.
    localOnly: true,
  },
];

/**
 * The FAQ groups the dialog shows. Cloud mode leads with the cloud questions
 * under their own heading and drops self-hosted-only ones, as the sidebar
 * drops self-hosted-only pages.
 */
export function helpFaqGroups(cloud: boolean): { title: string; faqs: Faq[] }[] {
  if (!cloud) return [{ title: 'Frequently Asked Questions', faqs: appFaqs }];
  return [
    { title: 'MockForge Cloud', faqs: cloudFaqs },
    { title: 'Workspaces and pages', faqs: appFaqs.filter((faq) => !faq.localOnly) },
  ];
}

interface HelpSupportProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

export function HelpSupport({ open, onOpenChange }: HelpSupportProps) {
  const cloud = isCloudMode();
  // The Quick Start walks through a self-hosted setup, so cloud opens on the FAQ.
  const [activeTab, setActiveTab] = useState(cloud ? 'faq' : 'quickstart');
  const isMac = navigator.userAgent.toUpperCase().indexOf('MAC') >= 0;
  const modKey = isMac ? '⌘' : 'Ctrl';

  const shortcuts = [
    { keys: `${modKey} + K`, description: 'Open command palette (pages, workspaces, search)' },
    { keys: 'Esc', description: 'Clear search / Close dialogs' },
    { keys: 'Shift + ?', description: 'Open Help & Support' },
  ];

  const faqGroups = helpFaqGroups(cloud);

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-3xl max-h-[90vh] overflow-y-auto bg-card">
        <DialogHeader className="space-y-2">
          <DialogTitle className="flex items-center gap-2 text-xl font-semibold text-foreground">
            <HelpCircle className="h-5 w-5" />
            Help & Support
          </DialogTitle>
          <DialogDescription className="text-sm text-muted-foreground leading-relaxed">
            Learn how to use MockForge effectively
          </DialogDescription>
          <DialogClose onClick={() => onOpenChange(false)} />
        </DialogHeader>

        <TabsProvider value={activeTab} onValueChange={setActiveTab}>
          <Tabs value={activeTab} onValueChange={setActiveTab} className="w-full">
            <TabsList className={`grid w-full ${cloud ? 'grid-cols-2' : 'grid-cols-3'} bg-muted`}>
              {!cloud && (
                <TabsTrigger value="quickstart" className="flex items-center gap-2 text-foreground data-[state=active]:text-foreground data-[state=active]:bg-card">
                  <Rocket className="h-4 w-4" />
                  <span className="hidden sm:inline">Quick Start</span>
                </TabsTrigger>
              )}
              <TabsTrigger value="shortcuts" className="flex items-center gap-2 text-foreground data-[state=active]:text-foreground data-[state=active]:bg-card">
                <Keyboard className="h-4 w-4" />
                <span className="hidden sm:inline">Shortcuts</span>
              </TabsTrigger>
              <TabsTrigger value="faq" className="flex items-center gap-2 text-foreground data-[state=active]:text-foreground data-[state=active]:bg-card">
                <MessageCircle className="h-4 w-4" />
                <span className="hidden sm:inline">FAQ</span>
              </TabsTrigger>
            </TabsList>

            {!cloud && <TabsContent value="quickstart" className="space-y-4 mt-4">
              <div className="space-y-6">
                <div>
                  <h3 className="text-lg font-semibold text-foreground mb-3">
                    Welcome to MockForge!
                  </h3>
                  <p className="text-sm text-muted-foreground mb-4">
                    MockForge is a powerful API mocking and testing platform. Here's how to get started:
                  </p>
                </div>

                <div className="space-y-4">
                  <div className="flex gap-3">
                    <div className="flex-shrink-0 w-8 h-8 bg-orange-100 dark:bg-orange-900 text-orange-600 dark:text-orange-300 rounded-full flex items-center justify-center font-semibold">
                      1
                    </div>
                    <div>
                      <h4 className="font-medium text-foreground mb-1">Create a Workspace</h4>
                      <p className="text-sm text-muted-foreground">
                        Start by creating a workspace to organize your mocks. Navigate to Workspaces and click "New Workspace".
                      </p>
                    </div>
                  </div>

                  <div className="flex gap-3">
                    <div className="flex-shrink-0 w-8 h-8 bg-orange-100 dark:bg-orange-900 text-orange-600 dark:text-orange-300 rounded-full flex items-center justify-center font-semibold">
                      2
                    </div>
                    <div>
                      <h4 className="font-medium text-foreground mb-1">Import or Create Fixtures</h4>
                      <p className="text-sm text-muted-foreground">
                        Import fixtures from OpenAPI/Swagger specs or create them manually in the Fixtures page.
                      </p>
                    </div>
                  </div>

                  <div className="flex gap-3">
                    <div className="flex-shrink-0 w-8 h-8 bg-orange-100 dark:bg-orange-900 text-orange-600 dark:text-orange-300 rounded-full flex items-center justify-center font-semibold">
                      3
                    </div>
                    <div>
                      <h4 className="font-medium text-foreground mb-1">Configure Services</h4>
                      <p className="text-sm text-muted-foreground">
                        Set up your mock services with specific routes, responses, and behaviors in the Services page.
                      </p>
                    </div>
                  </div>

                  <div className="flex gap-3">
                    <div className="flex-shrink-0 w-8 h-8 bg-orange-100 dark:bg-orange-900 text-orange-600 dark:text-orange-300 rounded-full flex items-center justify-center font-semibold">
                      4
                    </div>
                    <div>
                      <h4 className="font-medium text-foreground mb-1">Monitor & Test</h4>
                      <p className="text-sm text-muted-foreground">
                        Use the Logs and Metrics pages to monitor requests and the Testing page to validate your mocks.
                      </p>
                    </div>
                  </div>
                </div>
              </div>
            </TabsContent>}

            <TabsContent value="shortcuts" className="space-y-4 mt-4">
              <div className="space-y-4">
                <div>
                  <h3 className="text-lg font-semibold text-foreground mb-3">
                    Keyboard Shortcuts
                  </h3>
                  <p className="text-sm text-muted-foreground mb-4">
                    Use these shortcuts to navigate faster:
                  </p>
                </div>

                <div className="space-y-2">
                  {shortcuts.map((shortcut, index) => (
                    <div
                      key={index}
                      className="flex items-center justify-between p-3 bg-muted rounded-lg"
                    >
                      <span className="text-sm text-muted-foreground">
                        {shortcut.description}
                      </span>
                      <kbd className="px-3 py-1 text-sm font-mono bg-card dark:bg-gray-700 border border-border rounded shadow-sm text-foreground">
                        {shortcut.keys}
                      </kbd>
                    </div>
                  ))}
                </div>

                <div className="mt-6 p-4 bg-info-50 dark:bg-info-900/20 border border-info-200 dark:border-info-800 rounded-lg">
                  <p className="text-sm text-info-700 dark:text-info-200">
                    💡 Tip: You can enable/disable keyboard shortcuts in Preferences
                  </p>
                </div>
              </div>
            </TabsContent>

            <TabsContent value="faq" className="space-y-4 mt-4">
              <div className="space-y-6">
                {faqGroups.map((group) => (
                  <section key={group.title} aria-label={group.title} className="space-y-4">
                    <h3 className="text-lg font-semibold text-foreground">
                      {group.title}
                    </h3>
                    {group.faqs.map((faq) => (
                      <div
                        key={faq.question}
                        className="p-4 bg-muted rounded-lg"
                      >
                        <h4 className="font-medium text-foreground mb-2">
                          {faq.question}
                        </h4>
                        <p className="text-sm text-muted-foreground">
                          {faq.answer}
                        </p>
                      </div>
                    ))}
                  </section>
                ))}
              </div>
            </TabsContent>
          </Tabs>
        </TabsProvider>

        <DialogFooter className="flex items-center justify-between border-t border-border pt-4 mt-4 flex-wrap gap-y-2">
          <div className="flex items-center gap-4 text-sm flex-wrap">
            <Link
              to="/faq"
              onClick={() => onOpenChange(false)}
              className="flex items-center gap-1 text-muted-foreground hover:text-orange-600 dark:hover:text-orange-400 transition-colors"
            >
              <MessageCircle className="h-4 w-4" />
              Full FAQ
            </Link>
            <Link
              to="/support"
              onClick={() => onOpenChange(false)}
              className="flex items-center gap-1 text-muted-foreground hover:text-orange-600 dark:hover:text-orange-400 transition-colors"
            >
              <HelpCircle className="h-4 w-4" />
              Contact support
            </Link>
            <Link
              to="/legal/terms"
              onClick={() => onOpenChange(false)}
              className="flex items-center gap-1 text-muted-foreground hover:text-orange-600 dark:hover:text-orange-400 transition-colors"
            >
              Terms
            </Link>
            <Link
              to="/legal/privacy"
              onClick={() => onOpenChange(false)}
              className="flex items-center gap-1 text-muted-foreground hover:text-orange-600 dark:hover:text-orange-400 transition-colors"
            >
              Privacy
            </Link>
            <a
              href="https://github.com/SaaSy-Solutions/mockforge"
              target="_blank"
              rel="noopener noreferrer"
              className="flex items-center gap-1 text-muted-foreground hover:text-orange-600 dark:hover:text-orange-400 transition-colors"
            >
              <ExternalLink className="h-4 w-4" />
              GitHub
            </a>
            <a
              href={docsUrl()}
              target="_blank"
              rel="noopener noreferrer"
              className="flex items-center gap-1 text-muted-foreground hover:text-orange-600 dark:hover:text-orange-400 transition-colors"
            >
              <Book className="h-4 w-4" />
              {cloud ? 'Cloud Docs' : 'API Docs'}
            </a>
          </div>
          <Button
            type="button"
            onClick={() => onOpenChange(false)}
          >
            Close
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
