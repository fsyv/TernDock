import type { Disposable } from "./index.js";

/** A registry belongs to one trust boundary. Its reader never receives a
 * reference to the map. Entries are leases, even when a value is re-used. */
export class ProviderRegistry<Providers extends object> {
  readonly #entries = new Map<keyof Providers, { value: Providers[keyof Providers] }>();

  register<K extends keyof Providers>(id: K, value: Providers[K]): Disposable {
    if (this.#entries.has(id)) throw new Error("Provider already registered: " + String(id));
    const entry = { value };
    this.#entries.set(id, entry);
    return Object.freeze({
      dispose: () => {
        if (this.#entries.get(id) === entry) this.#entries.delete(id);
      },
    });
  }

  get<K extends keyof Providers>(id: K): Providers[K] | undefined {
    return this.#entries.get(id)?.value as Providers[K] | undefined;
  }

  has(id: keyof Providers): boolean {
    return this.#entries.has(id);
  }

  clear(): void {
    this.#entries.clear();
  }

  /** Select a fixed set of dependencies for a consumer. This composes already
   * authorized capabilities, and does not itself confer any host permissions. */
  select<K extends keyof Providers>(...ids: K[]): Readonly<Pick<Providers, K>> {
    const selected = Object.create(null) as Pick<Providers, K>;
    for (const id of ids) {
      if (!this.has(id)) throw new Error("Provider unavailable: " + String(id));
      selected[id] = this.get(id)!;
    }
    return Object.freeze(selected);
  }
}

/** Internal or bundled plugins can be checked exhaustively at composition time. */
export function providerCatalog<const T extends Record<string, unknown>>(entries: T): Readonly<T> {
  const registry = new ProviderRegistry<T>();
  const ids = Object.keys(entries) as (keyof T)[];
  for (const id of ids) registry.register(id, entries[id]);
  return registry.select(...ids);
}
