import { relay } from "../_shared";

async function handle(req: Request) {
  return relay(req);
}

export async function GET(req: Request) {
  return handle(req);
}

export { handle as POST };
