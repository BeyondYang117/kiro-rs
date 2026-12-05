const API_KEY_STORAGE_KEY = 'adminApiKey'

// Clear credentials persisted by older releases. Never migrate them into the session.
for (const name of ['localStorage', 'sessionStorage'] as const) {
  try { window[name].removeItem(API_KEY_STORAGE_KEY) } catch { /* storage may be disabled */ }
}
let apiKey: string | null = null
export const storage = {
  getApiKey: () => apiKey,
  setApiKey: (key: string) => { apiKey = key },
  removeApiKey: () => { apiKey = null },
}
