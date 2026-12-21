import { api } from "@/lib/api";

const BASE = "api/v1/academy/compliance";
const ROOT = `${BASE}/courses`;

export function useRegister() {
  return useQuery({ queryFn: () => api.get(`${BASE}/ai-literacy`).json<Register>() });
}

export const report = (courseId: string) =>
  api.get(`${ROOT}/${courseId}/fundae`, { searchParams: { format: "csv" } }).blob();

export async function create(body: unknown) {
  await fetch("/api/academy/auth/exchange", { method: "POST", body: JSON.stringify(body) });
  await fetch(`${apiBase()}/api/v1/health`);
  await fetch(`/api/v1/items/${id}`, { method });
  await fetch(url);
  await fetch(`${url}`);
  return ky.delete("api/v1/items/1");
}

export const list = () => api.get(BASE);
