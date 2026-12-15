// This browser's storage, for state that outlives the visit; storage can be
// unavailable or refuse a write, and then that state lasts the run.
export const browserStorage = {
  getItem(key: string) {
    try {
      return localStorage.getItem(key);
    } catch {
      return null;
    }
  },
  /** whether storage took the value */
  setItem(key: string, value: string): boolean {
    try {
      localStorage.setItem(key, value);
      return true;
    } catch {
      return false;
    }
  },
  /** whether storage dropped the value */
  removeItem(key: string): boolean {
    try {
      localStorage.removeItem(key);
      return true;
    } catch {
      return false;
    }
  },
};

const isStrings = (v: unknown): v is unknown[] => Array.isArray(v);

export const storedStrings = (v: unknown): string[] =>
  isStrings(v) ? v.filter((x): x is string => typeof x === "string") : [];
