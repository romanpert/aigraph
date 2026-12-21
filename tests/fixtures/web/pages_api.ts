import type { NextApiRequest, NextApiResponse } from "next";
import { withAuth } from "../../../lib/auth";

async function handler(req: NextApiRequest, res: NextApiResponse) {
  switch (req.method) {
    case "GET":
      return res.json({ id: req.query.id });
    default:
      return res.status(405).end();
  }
}

export const config = { api: { bodyParser: false } };

export default withAuth(handler);
