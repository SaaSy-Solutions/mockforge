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
